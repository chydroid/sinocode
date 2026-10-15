// =============================================================================
// SinoCode Core - Overnight 后台持续运行模式
// =============================================================================
// 借鉴 jcode `jcode-overnight-core`：
// - 后台持续运行 Agent，处理任务队列
// - 支持任务优先级和调度
// - 支持会话持久化和恢复
// - 支持空闲时自动休眠和唤醒
// - 内存管理：定期清理和压缩
// - Task Cards：结构化任务卡片，含依赖、预估、重试策略
// - Preflight：预执行检查（环境验证、依赖检查、资源估算）
// - Coordinator：任务协调器（动态调度、进度监控、结果聚合）
//
// Overnight 模式的核心价值：
//   用户在夜间/离开时让 SinoCode 持续处理积压任务，
//   如代码审查、测试生成、文档编写、重构等。
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

// =============================================================================
// 配置
// =============================================================================

/// Overnight 模式配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvernightConfig {
    /// 是否启用 Overnight 模式
    #[serde(default)]
    pub enabled: bool,
    /// 最大并发任务数
    #[serde(default = "default_max_concurrent_tasks")]
    pub max_concurrent_tasks: usize,
    /// 单个任务最大执行时间（秒）
    #[serde(default = "default_max_task_duration_secs")]
    pub max_task_duration_secs: u64,
    /// 空闲超时（秒），超时后自动休眠
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    /// 是否在系统空闲时自动启动
    #[serde(default)]
    pub auto_start_on_idle: bool,
    /// 任务队列最大容量
    #[serde(default = "default_max_queue_size")]
    pub max_queue_size: usize,
    /// 结果保存目录
    #[serde(default)]
    pub results_dir: Option<String>,
    /// 是否在任务完成后发送通知
    #[serde(default)]
    pub notify_on_completion: bool,
}

fn default_max_concurrent_tasks() -> usize {
    1
}
fn default_max_task_duration_secs() -> u64 {
    3600
}
fn default_idle_timeout_secs() -> u64 {
    300
}
fn default_max_queue_size() -> usize {
    100
}

impl Default for OvernightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent_tasks: default_max_concurrent_tasks(),
            max_task_duration_secs: default_max_task_duration_secs(),
            idle_timeout_secs: default_idle_timeout_secs(),
            auto_start_on_idle: false,
            max_queue_size: default_max_queue_size(),
            results_dir: None,
            notify_on_completion: false,
        }
    }
}

// =============================================================================
// 任务状态
// =============================================================================

/// Overnight 任务状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OvernightTaskStatus {
    /// 等待执行
    Pending,
    /// 执行中
    Running,
    /// 已完成
    Completed,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
    /// 已暂停
    Paused,
}

impl std::fmt::Display for OvernightTaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "等待中"),
            Self::Running => write!(f, "执行中"),
            Self::Completed => write!(f, "已完成"),
            Self::Failed => write!(f, "失败"),
            Self::Cancelled => write!(f, "已取消"),
            Self::Paused => write!(f, "已暂停"),
        }
    }
}

// =============================================================================
// 任务
// =============================================================================

/// Overnight 任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvernightTask {
    /// 任务 ID
    pub id: String,
    /// 任务名称
    pub name: String,
    /// 任务描述/提示词
    pub prompt: String,
    /// 优先级（1-10，10 最高）
    pub priority: u8,
    /// 任务状态
    pub status: OvernightTaskStatus,
    /// 创建时间
    pub created_at: String,
    /// 开始时间
    pub started_at: Option<String>,
    /// 完成时间
    pub completed_at: Option<String>,
    /// 执行结果
    pub result: Option<String>,
    /// 错误信息
    pub error: Option<String>,
    /// 工作目录
    pub working_dir: Option<String>,
    /// 关联的会话 ID
    pub session_id: Option<String>,
    /// 标签（用于分类）
    pub tags: Vec<String>,
}

impl OvernightTask {
    /// 创建新任务
    pub fn new(name: impl Into<String>, prompt: impl Into<String>, priority: u8) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        Self {
            id,
            name: name.into(),
            prompt: prompt.into(),
            priority: priority.clamp(1, 10),
            status: OvernightTaskStatus::Pending,
            created_at: Utc::now().to_rfc3339(),
            started_at: None,
            completed_at: None,
            result: None,
            error: None,
            working_dir: None,
            session_id: None,
            tags: Vec::new(),
        }
    }

    /// 设置工作目录
    pub fn with_working_dir(mut self, dir: impl Into<String>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// 设置会话 ID
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// 添加标签
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }
}

// =============================================================================
// 优先级队列包装（用于 BinaryHeap，高优先级先出）
// =============================================================================

/// 优先级队列条目
#[derive(Debug, Clone)]
struct PriorityTask {
    task: OvernightTask,
}

impl PriorityTask {
    fn new(task: OvernightTask) -> Self {
        Self { task }
    }
}

impl PartialEq for PriorityTask {
    fn eq(&self, other: &Self) -> bool {
        self.task.priority == other.task.priority
    }
}

impl Eq for PriorityTask {}

impl PartialOrd for PriorityTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PriorityTask {
    fn cmp(&self, other: &Self) -> Ordering {
        self.task.priority.cmp(&other.task.priority)
    }
}

// =============================================================================
// Overnight 状态
// =============================================================================

/// Overnight 管理器状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OvernightState {
    /// 空闲
    Idle,
    /// 运行中
    Running,
    /// 已暂停
    Paused,
    /// 已停止
    Stopped,
    /// 休眠中（等待新任务）
    Sleeping,
}

impl std::fmt::Display for OvernightState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Idle => write!(f, "空闲"),
            Self::Running => write!(f, "运行中"),
            Self::Paused => write!(f, "已暂停"),
            Self::Stopped => write!(f, "已停止"),
            Self::Sleeping => write!(f, "休眠中"),
        }
    }
}

// =============================================================================
// 统计信息
// =============================================================================

/// Overnight 统计信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvernightStats {
    /// 总提交数
    pub total_submitted: u64,
    /// 总完成数
    pub total_completed: u64,
    /// 总失败数
    pub total_failed: u64,
    /// 当前运行中任务数
    pub currently_running: usize,
    /// 队列大小
    pub queue_size: usize,
    /// 运行时间（秒）
    pub uptime_secs: u64,
    /// 当前状态
    pub state: String,
}

// =============================================================================
// Task Cards - 结构化任务卡片
// =============================================================================
// 借鉴 jcode-overnight-core 的 Task Card 设计：
// - 每个任务携带完整的元数据卡片
// - 支持依赖关系、预估工时、重试策略
// - 支持任务模板和批量生成

/// 任务预估
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskEstimate {
    /// 预估耗时（分钟）
    pub estimated_minutes: u64,
    /// 预估 Token 消耗
    pub estimated_tokens: u64,
    /// 预估工具调用次数
    pub estimated_tool_calls: u64,
    /// 置信度（0.0-1.0）
    pub confidence: f64,
}

impl Default for TaskEstimate {
    fn default() -> Self {
        Self {
            estimated_minutes: 5,
            estimated_tokens: 1000,
            estimated_tool_calls: 5,
            confidence: 0.5,
        }
    }
}

/// 任务依赖
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDependency {
    /// 依赖的任务 ID
    pub task_id: String,
    /// 依赖类型
    pub dep_type: TaskDependencyType,
    /// 是否可选（可选依赖失败后仍可继续）
    pub optional: bool,
}

/// 依赖类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDependencyType {
    /// 硬依赖：必须成功完成
    Hard,
    /// 软依赖：完成即可（无论成败）
    Soft,
    /// 数据依赖：需要前序任务的输出数据
    Data,
    /// 时序依赖：仅需前序任务先执行
    Temporal,
}

/// 任务重试策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRetryPolicy {
    /// 最大重试次数
    pub max_retries: u32,
    /// 重试间隔（秒）
    pub retry_delay_secs: u64,
    /// 是否使用指数退避
    pub exponential_backoff: bool,
    /// 退避倍率
    pub backoff_multiplier: f64,
    /// 最大退避间隔（秒）
    pub max_backoff_secs: u64,
    /// 可重试的错误模式（正则）
    pub retry_on_patterns: Vec<String>,
}

impl Default for TaskRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            retry_delay_secs: 30,
            exponential_backoff: true,
            backoff_multiplier: 2.0,
            max_backoff_secs: 600,
            retry_on_patterns: vec![
                "timeout".to_string(),
                "rate.?limit".to_string(),
                "connection.*reset".to_string(),
                "temporary.*fail".to_string(),
            ],
        }
    }
}

/// 任务卡片（增强版 OvernightTask）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvernightTaskCard {
    /// 基础任务信息
    pub task: OvernightTask,
    /// 依赖列表
    #[serde(default)]
    pub dependencies: Vec<TaskDependency>,
    /// 任务预估
    #[serde(default)]
    pub estimate: Option<TaskEstimate>,
    /// 重试策略
    #[serde(default)]
    pub retry_policy: TaskRetryPolicy,
    /// 当前重试次数
    #[serde(default)]
    pub retry_count: u32,
    /// 进度百分比（0-100）
    #[serde(default)]
    pub progress: u8,
    /// 进度描述
    #[serde(default)]
    pub progress_message: Option<String>,
    /// 任务类型
    #[serde(default)]
    pub task_type: OvernightTaskType,
    /// 是否可并行执行
    #[serde(default)]
    pub parallelizable: bool,
    /// 任务分组
    #[serde(default)]
    pub group: Option<String>,
    /// 执行日志（最近 N 条）
    #[serde(default)]
    pub execution_log: Vec<TaskLogEntry>,
    /// 预检结果
    #[serde(default)]
    pub preflight_result: Option<PreflightResult>,
}

/// 任务类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OvernightTaskType {
    /// 代码审查
    CodeReview,
    /// 测试生成
    TestGeneration,
    /// 文档编写
    Documentation,
    /// 代码重构
    Refactoring,
    /// 依赖更新
    DependencyUpdate,
    /// 代码搜索
    CodeSearch,
    /// 通用任务
    #[default]
    General,
}

impl std::fmt::Display for OvernightTaskType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CodeReview => write!(f, "代码审查"),
            Self::TestGeneration => write!(f, "测试生成"),
            Self::Documentation => write!(f, "文档编写"),
            Self::Refactoring => write!(f, "代码重构"),
            Self::DependencyUpdate => write!(f, "依赖更新"),
            Self::CodeSearch => write!(f, "代码搜索"),
            Self::General => write!(f, "通用任务"),
        }
    }
}

/// 任务日志条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskLogEntry {
    /// 时间戳
    pub timestamp: String,
    /// 日志级别
    pub level: TaskLogLevel,
    /// 消息
    pub message: String,
}

/// 日志级别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

impl OvernightTaskCard {
    /// 从 OvernightTask 创建卡片
    pub fn from_task(task: OvernightTask) -> Self {
        Self {
            task,
            dependencies: Vec::new(),
            estimate: None,
            retry_policy: TaskRetryPolicy::default(),
            retry_count: 0,
            progress: 0,
            progress_message: None,
            task_type: OvernightTaskType::General,
            parallelizable: false,
            group: None,
            execution_log: Vec::new(),
            preflight_result: None,
        }
    }

    /// 添加依赖
    pub fn with_dependency(
        mut self,
        task_id: impl Into<String>,
        dep_type: TaskDependencyType,
        optional: bool,
    ) -> Self {
        self.dependencies.push(TaskDependency {
            task_id: task_id.into(),
            dep_type,
            optional,
        });
        self
    }

    /// 设置预估
    pub fn with_estimate(mut self, estimate: TaskEstimate) -> Self {
        self.estimate = Some(estimate);
        self
    }

    /// 设置重试策略
    pub fn with_retry_policy(mut self, policy: TaskRetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    /// 设置任务类型
    pub fn with_type(mut self, task_type: OvernightTaskType) -> Self {
        self.task_type = task_type;
        self
    }

    /// 设置可并行
    pub fn parallelizable(mut self) -> Self {
        self.parallelizable = true;
        self
    }

    /// 设置分组
    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// 添加日志
    pub fn add_log(&mut self, level: TaskLogLevel, message: impl Into<String>) {
        const MAX_LOG_ENTRIES: usize = 50;
        if self.execution_log.len() >= MAX_LOG_ENTRIES {
            self.execution_log.remove(0);
        }
        self.execution_log.push(TaskLogEntry {
            timestamp: Utc::now().to_rfc3339(),
            level,
            message: message.into(),
        });
    }

    /// 检查所有硬依赖是否满足
    pub fn hard_dependencies_satisfied(
        &self,
        completed: &HashMap<String, OvernightTaskStatus>,
    ) -> bool {
        for dep in &self.dependencies {
            if dep.dep_type == TaskDependencyType::Hard || dep.dep_type == TaskDependencyType::Data
            {
                match completed.get(&dep.task_id) {
                    Some(OvernightTaskStatus::Completed) => {}
                    _ => {
                        if !dep.optional {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// 是否应该重试
    pub fn should_retry(&self, error_msg: &str) -> bool {
        if self.retry_count >= self.retry_policy.max_retries {
            return false;
        }
        let error_lower = error_msg.to_lowercase();
        self.retry_policy.retry_on_patterns.iter().any(|pattern| {
            regex::Regex::new(pattern)
                .map(|re| re.is_match(&error_lower))
                .unwrap_or(false)
        })
    }

    /// 计算下次重试延迟
    pub fn next_retry_delay(&self) -> Duration {
        if !self.retry_policy.exponential_backoff {
            return Duration::from_secs(self.retry_policy.retry_delay_secs);
        }
        let delay = self.retry_policy.retry_delay_secs as f64
            * self
                .retry_policy
                .backoff_multiplier
                .powi(self.retry_count as i32);
        let capped = delay.min(self.retry_policy.max_backoff_secs as f64);
        Duration::from_secs(capped as u64)
    }
}

// =============================================================================
// Preflight - 预执行检查系统
// =============================================================================
// 借鉴 jcode-overnight-core 的 Preflight 设计：
// - 环境验证（工具链、网络、权限）
// - 依赖检查（文件存在性、Git 状态）
// - 资源估算（磁盘空间、内存）
// - 风险评估

/// 预检结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightResult {
    /// 是否全部通过
    pub all_passed: bool,
    /// 检查项列表
    pub checks: Vec<PreflightCheck>,
    /// 警告（不阻塞但建议注意）
    pub warnings: Vec<String>,
    /// 阻塞性错误
    pub errors: Vec<String>,
    /// 执行时间
    pub executed_at: String,
}

/// 预检检查项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightCheck {
    /// 检查名称
    pub name: String,
    /// 检查类别
    pub category: PreflightCategory,
    /// 是否通过
    pub passed: bool,
    /// 详细信息
    pub detail: String,
    /// 严重级别
    pub severity: PreflightSeverity,
}

/// 预检类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightCategory {
    /// 环境检查（工具链、SDK）
    Environment,
    /// 文件系统检查
    FileSystem,
    /// 网络检查
    Network,
    /// Git 状态检查
    Git,
    /// 权限检查
    Permission,
    /// 资源检查（磁盘、内存）
    Resource,
    /// 自定义检查
    Custom,
}

/// 预检严重级别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightSeverity {
    /// 信息
    Info,
    /// 警告
    Warning,
    /// 错误（阻塞）
    Error,
    /// 致命（立即中止）
    Fatal,
}

/// 预检执行器
pub struct PreflightRunner {
    /// 工作目录
    working_dir: PathBuf,
    /// 自定义检查
    #[allow(clippy::type_complexity)]
    custom_checks: Vec<Box<dyn Fn(&OvernightTaskCard) -> PreflightCheck + Send + Sync>>,
}

impl PreflightRunner {
    /// 创建预检执行器
    pub fn new(working_dir: impl Into<PathBuf>) -> Self {
        Self {
            working_dir: working_dir.into(),
            custom_checks: Vec::new(),
        }
    }

    /// 添加自定义检查
    pub fn add_custom_check(
        &mut self,
        check: impl Fn(&OvernightTaskCard) -> PreflightCheck + Send + Sync + 'static,
    ) {
        self.custom_checks.push(Box::new(check));
    }

    /// 执行预检
    pub fn run(&self, card: &OvernightTaskCard) -> PreflightResult {
        let mut checks = Vec::new();
        let mut warnings = Vec::new();
        let mut errors = Vec::new();

        // 1. 环境检查
        self.check_environment(&mut checks, &mut warnings, &mut errors);

        // 2. 文件系统检查
        self.check_filesystem(&mut checks, &mut warnings, &mut errors, card);

        // 3. Git 状态检查
        self.check_git(&mut checks, &mut warnings, &mut errors);

        // 4. 资源检查
        self.check_resources(&mut checks, &mut warnings, &mut errors);

        // 5. 自定义检查
        for custom_check in &self.custom_checks {
            let check = custom_check(card);
            if !check.passed {
                match check.severity {
                    PreflightSeverity::Error | PreflightSeverity::Fatal => {
                        errors.push(check.name.clone());
                    }
                    PreflightSeverity::Warning => {
                        warnings.push(check.name.clone());
                    }
                    _ => {}
                }
            }
            checks.push(check);
        }

        let all_passed = errors.is_empty();

        PreflightResult {
            all_passed,
            checks,
            warnings,
            errors,
            executed_at: Utc::now().to_rfc3339(),
        }
    }

    fn check_environment(
        &self,
        checks: &mut Vec<PreflightCheck>,
        warnings: &mut Vec<String>,
        _errors: &mut Vec<String>,
    ) {
        // 检查 Git 是否可用
        let git_available = {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                let mut cmd = std::process::Command::new("git");
                cmd.arg("--version").creation_flags(0x08000000);
                cmd.output()
            }
            #[cfg(not(target_os = "windows"))]
            std::process::Command::new("git").arg("--version").output()
        }
        .map(|o| o.status.success())
        .unwrap_or(false);
        let check = PreflightCheck {
            name: "Git 可用".to_string(),
            category: PreflightCategory::Environment,
            passed: git_available,
            detail: if git_available {
                "Git 已安装".to_string()
            } else {
                "Git 未安装或不在 PATH 中".to_string()
            },
            severity: PreflightSeverity::Warning,
        };
        if !check.passed {
            warnings.push("Git 不可用，部分操作可能受限".to_string());
        }
        checks.push(check);

        // 检查 Rust 工具链（如果工作目录是 Rust 项目）
        if self.working_dir.join("Cargo.toml").exists() {
            let rust_available = {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let mut cmd = std::process::Command::new("rustc");
                    cmd.arg("--version").creation_flags(0x08000000);
                    cmd.output()
                }
                #[cfg(not(target_os = "windows"))]
                std::process::Command::new("rustc")
                    .arg("--version")
                    .output()
            }
            .map(|o| o.status.success())
            .unwrap_or(false);
            let check = PreflightCheck {
                name: "Rust 工具链".to_string(),
                category: PreflightCategory::Environment,
                passed: rust_available,
                detail: if rust_available {
                    "Rust 已安装".to_string()
                } else {
                    "Rust 未安装或不在 PATH 中".to_string()
                },
                severity: PreflightSeverity::Warning,
            };
            if !check.passed {
                warnings.push("Rust 工具链不可用".to_string());
            }
            checks.push(check);
        }
    }

    fn check_filesystem(
        &self,
        checks: &mut Vec<PreflightCheck>,
        warnings: &mut Vec<String>,
        _errors: &mut Vec<String>,
        card: &OvernightTaskCard,
    ) {
        // 检查工作目录是否存在
        let wd_exists = self.working_dir.exists();
        checks.push(PreflightCheck {
            name: "工作目录存在".to_string(),
            category: PreflightCategory::FileSystem,
            passed: wd_exists,
            detail: if wd_exists {
                format!("工作目录: {}", self.working_dir.display())
            } else {
                format!("工作目录不存在: {}", self.working_dir.display())
            },
            severity: PreflightSeverity::Error,
        });

        // 检查任务指定的工作目录
        if let Some(ref task_wd) = card.task.working_dir {
            let task_path = PathBuf::from(task_wd);
            let exists = task_path.exists();
            if !exists {
                warnings.push(format!("任务工作目录不存在: {}", task_wd));
            }
            checks.push(PreflightCheck {
                name: "任务工作目录".to_string(),
                category: PreflightCategory::FileSystem,
                passed: exists,
                detail: task_wd.clone(),
                severity: PreflightSeverity::Warning,
            });
        }
    }

    fn check_git(
        &self,
        checks: &mut Vec<PreflightCheck>,
        warnings: &mut Vec<String>,
        _errors: &mut Vec<String>,
    ) {
        // 检查是否有未提交的更改
        let git_dir = self.working_dir.join(".git");
        if git_dir.exists() {
            let dirty = {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let mut cmd = std::process::Command::new("git");
                    cmd.args(["diff", "--quiet"])
                        .current_dir(&self.working_dir)
                        .creation_flags(0x08000000);
                    cmd.status()
                }
                #[cfg(not(target_os = "windows"))]
                std::process::Command::new("git")
                    .args(["diff", "--quiet"])
                    .current_dir(&self.working_dir)
                    .status()
            }
            .map(|s| !s.success())
            .unwrap_or(false);
            let staged = {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let mut cmd = std::process::Command::new("git");
                    cmd.args(["diff", "--cached", "--quiet"])
                        .current_dir(&self.working_dir)
                        .creation_flags(0x08000000);
                    cmd.status()
                }
                #[cfg(not(target_os = "windows"))]
                std::process::Command::new("git")
                    .args(["diff", "--cached", "--quiet"])
                    .current_dir(&self.working_dir)
                    .status()
            }
            .map(|s| !s.success())
            .unwrap_or(false);

            let has_changes = dirty || staged;
            checks.push(PreflightCheck {
                name: "Git 工作区干净".to_string(),
                category: PreflightCategory::Git,
                passed: !has_changes,
                detail: if has_changes {
                    "存在未提交的更改".to_string()
                } else {
                    "工作区干净".to_string()
                },
                severity: PreflightSeverity::Warning,
            });
            if has_changes {
                warnings.push("Git 工作区有未提交的更改，建议先提交".to_string());
            }
        }
    }

    fn check_resources(
        &self,
        checks: &mut Vec<PreflightCheck>,
        warnings: &mut Vec<String>,
        _errors: &mut Vec<String>,
    ) {
        // 检查磁盘空间（工作目录所在分区）
        if let Ok(disk_info) = disk_space(&self.working_dir) {
            let low_space = disk_info.available_gb < 1.0;
            checks.push(PreflightCheck {
                name: "磁盘空间充足".to_string(),
                category: PreflightCategory::Resource,
                passed: !low_space,
                detail: format!(
                    "可用: {:.1}GB / 总计: {:.1}GB",
                    disk_info.available_gb, disk_info.total_gb
                ),
                severity: PreflightSeverity::Warning,
            });
            if low_space {
                warnings.push(format!(
                    "磁盘空间不足（仅剩 {:.1}GB）",
                    disk_info.available_gb
                ));
            }
        }
    }
}

/// 磁盘空间信息
struct DiskInfo {
    available_gb: f64,
    total_gb: f64,
}

#[allow(clippy::ptr_arg)]
fn disk_space(path: &PathBuf) -> Result<DiskInfo, String> {
    // 使用平台无关的方式获取磁盘空间
    #[cfg(windows)]
    {
        // 在 Windows 上通过 PowerShell 获取磁盘空间信息
        let parent = path.canonicalize().unwrap_or_else(|_| path.clone());
        let drive = parent
            .to_str()
            .and_then(|s| s.chars().next())
            .map(|c| format!("{}:", c))
            .filter(|d| {
                // 严格校验：仅允许 [a-zA-Z]: 格式，防止 UNC 路径注入
                d.len() == 2 && d.ends_with(':') && d.chars().next().unwrap().is_ascii_alphabetic()
            })
            .unwrap_or_else(|| "C:".to_string());

        let output = {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                // v1.0.326：优先 pwsh 7，避免 Windows PowerShell 5.1 的编码/引号问题
                let mut cmd = std::process::Command::new(
                    sinocode_tools::executor::windows_shell_program(),
                );
                cmd.args([
                    "-NoProfile",
                    "-Command",
                    &format!(
                        "Get-PSDrive -Name {} | Select-Object Used,Free | ForEach-Object {{ $_.Used + $_.Free }},{{ $_.Free }}",
                        drive
                    ),
                ])
                .creation_flags(0x08000000);
                cmd.output()
            }
            #[cfg(not(target_os = "windows"))]
            {
                std::process::Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-Command",
                        &format!(
                            "Get-PSDrive -Name {} | Select-Object Used,Free | ForEach-Object {{ $_.Used + $_.Free }},{{ $_.Free }}",
                            drive
                        ),
                    ])
                    .output()
            }
        }
        .map_err(|e| format!("无法获取磁盘空间: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let lines: Vec<&str> = stdout.trim().lines().collect();
            if lines.len() >= 2 {
                let total: f64 = lines[0]
                    .trim()
                    .parse()
                    .unwrap_or(100.0 * 1024.0 * 1024.0 * 1024.0);
                let free: f64 = lines[1]
                    .trim()
                    .parse()
                    .unwrap_or(10.0 * 1024.0 * 1024.0 * 1024.0);
                return Ok(DiskInfo {
                    available_gb: free / (1024.0 * 1024.0 * 1024.0),
                    total_gb: total / (1024.0 * 1024.0 * 1024.0),
                });
            }
        }
        // 降级：返回默认值
        Ok(DiskInfo {
            available_gb: 10.0,
            total_gb: 100.0,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(DiskInfo {
            available_gb: 10.0,
            total_gb: 100.0,
        })
    }
}

// =============================================================================
// Coordinator - 任务协调器
// =============================================================================
// 借鉴 jcode-overnight-core 的 Coordinator 设计：
// - 动态任务调度（考虑依赖、优先级、资源）
// - 批处理优化（将可并行任务分组执行）
// - 进度监控和报告
// - 结果聚合和后处理

/// 协调器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoordinatorConfig {
    /// 最大并行任务数
    pub max_parallel: usize,
    /// 批处理大小
    pub batch_size: usize,
    /// 批次间延迟（秒）
    pub batch_delay_secs: u64,
    /// 是否启用自适应调度
    pub adaptive_scheduling: bool,
    /// 进度报告间隔（秒）
    pub progress_report_interval_secs: u64,
    /// 失败后是否继续执行其他任务
    pub continue_on_failure: bool,
    /// 结果聚合模式
    pub aggregation_mode: AggregationMode,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            max_parallel: 2,
            batch_size: 5,
            batch_delay_secs: 10,
            adaptive_scheduling: true,
            progress_report_interval_secs: 30,
            continue_on_failure: true,
            aggregation_mode: AggregationMode::Summary,
        }
    }
}

/// 结果聚合模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregationMode {
    /// 摘要模式：只返回摘要
    Summary,
    /// 完整模式：返回所有结果
    Full,
    /// 合并模式：合并相似结果
    Merged,
    /// 仅错误：只返回失败的结果
    ErrorsOnly,
}

/// 协调器进度报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoordinatorProgress {
    /// 总任务数
    pub total_tasks: usize,
    /// 已完成
    pub completed: usize,
    /// 进行中
    pub in_progress: usize,
    /// 等待中
    pub pending: usize,
    /// 失败
    pub failed: usize,
    /// 跳过
    pub skipped: usize,
    /// 整体进度百分比
    pub overall_progress: f64,
    /// 预估剩余时间（分钟）
    pub estimated_remaining_minutes: f64,
    /// 当前批次
    pub current_batch: usize,
    /// 总批次数
    pub total_batches: usize,
    /// 最近完成的任务
    pub recently_completed: Vec<String>,
    /// 最近失败的任务
    pub recently_failed: Vec<(String, String)>,
    /// 报告时间
    pub reported_at: String,
}

/// 任务卡片队列最大容量
///
/// R8-FIX-002: 防止 `task_cards` VecDeque 无界增长导致内存问题。
/// 借鉴 jcode 的任务队列上限设计，超过上限时拒绝添加新任务。
pub const MAX_TASK_CARDS: usize = 500;

/// 任务协调器
#[allow(clippy::type_complexity)]
pub struct TaskCoordinator {
    config: CoordinatorConfig,
    /// 任务卡片队列
    task_cards: VecDeque<OvernightTaskCard>,
    /// 已完成任务状态
    completed_status: HashMap<String, OvernightTaskStatus>,
    /// 已完成任务结果
    completed_results: HashMap<String, String>,
    /// 开始时间
    started_at: Option<Instant>,
    /// 预检执行器
    preflight_runner: Option<PreflightRunner>,
    /// 进度回调
    progress_callback: Option<Box<dyn Fn(&CoordinatorProgress) + Send + Sync>>,
}

impl TaskCoordinator {
    /// 创建协调器
    pub fn new(config: CoordinatorConfig) -> Self {
        Self {
            config,
            task_cards: VecDeque::new(),
            completed_status: HashMap::new(),
            completed_results: HashMap::new(),
            started_at: None,
            preflight_runner: None,
            progress_callback: None,
        }
    }

    /// 设置预检执行器
    pub fn set_preflight_runner(&mut self, runner: PreflightRunner) {
        self.preflight_runner = Some(runner);
    }

    /// 设置进度回调
    pub fn set_progress_callback(
        &mut self,
        callback: impl Fn(&CoordinatorProgress) + Send + Sync + 'static,
    ) {
        self.progress_callback = Some(Box::new(callback));
    }

    /// 添加任务卡片
    ///
    /// R8-FIX-002: 限制队列最大容量，超过 MAX_TASK_CARDS 时拒绝添加。
    /// 返回 `true` 表示添加成功，`false` 表示队列已满。
    pub fn add_card(&mut self, card: OvernightTaskCard) -> bool {
        if self.task_cards.len() >= MAX_TASK_CARDS {
            warn!(
                "任务卡片队列已满（{} 个），拒绝添加任务: {}",
                MAX_TASK_CARDS, card.task.id
            );
            return false;
        }
        self.task_cards.push_back(card);
        true
    }

    /// 批量添加任务卡片
    ///
    /// R8-FIX-002: 限制队列最大容量，超过 MAX_TASK_CARDS 时只添加能容纳的部分。
    /// 返回实际添加的数量。
    pub fn add_cards(&mut self, cards: Vec<OvernightTaskCard>) -> usize {
        let available = MAX_TASK_CARDS.saturating_sub(self.task_cards.len());
        if available == 0 {
            warn!("任务卡片队列已满（{} 个），拒绝批量添加", MAX_TASK_CARDS);
            return 0;
        }
        let to_add = cards.len().min(available);
        if to_add < cards.len() {
            warn!(
                "任务卡片队列容量不足，只添加 {}/{} 个任务",
                to_add,
                cards.len()
            );
        }
        self.task_cards.extend(cards.into_iter().take(to_add));
        to_add
    }

    /// 对任务进行预检
    pub fn preflight_all(&self) -> Vec<(String, PreflightResult)> {
        let runner = match &self.preflight_runner {
            Some(r) => r,
            None => return Vec::new(),
        };

        self.task_cards
            .iter()
            .map(|card| {
                let result = runner.run(card);
                (card.task.id.clone(), result)
            })
            .collect()
    }

    /// 获取下一批可执行的任务（考虑依赖关系）
    pub fn next_batch(&self) -> Vec<&OvernightTaskCard> {
        let mut batch = Vec::new();
        let mut batch_ids = Vec::new();

        for card in &self.task_cards {
            // 跳过已完成的任务
            if self.completed_status.contains_key(&card.task.id) {
                continue;
            }
            // 检查依赖
            if !card.hard_dependencies_satisfied(&self.completed_status) {
                continue;
            }
            // 并行限制
            if card.parallelizable {
                batch.push(card);
                batch_ids.push(card.task.id.clone());
            } else if batch.is_empty() {
                // 非并行任务只能单独执行
                batch.push(card);
                batch_ids.push(card.task.id.clone());
                break;
            }

            if batch.len() >= self.config.max_parallel {
                break;
            }
        }

        batch
    }

    /// 标记任务完成
    pub fn mark_completed(&mut self, task_id: &str, result: String) {
        self.completed_status
            .insert(task_id.to_string(), OvernightTaskStatus::Completed);
        self.completed_results.insert(task_id.to_string(), result);
        // 移除已完成的任务卡片
        self.task_cards.retain(|c| c.task.id != task_id);
    }

    /// 标记任务失败
    pub fn mark_failed(&mut self, task_id: &str, error: String) {
        self.completed_status
            .insert(task_id.to_string(), OvernightTaskStatus::Failed);
        self.completed_results.insert(task_id.to_string(), error);
        self.task_cards.retain(|c| c.task.id != task_id);
    }

    /// 标记任务跳过
    pub fn mark_skipped(&mut self, task_id: &str) {
        self.completed_status
            .insert(task_id.to_string(), OvernightTaskStatus::Cancelled);
        self.task_cards.retain(|c| c.task.id != task_id);
    }

    /// 生成进度报告
    pub fn generate_progress(&self) -> CoordinatorProgress {
        let total = self.total_tasks();
        let completed = self
            .completed_status
            .values()
            .filter(|s| **s == OvernightTaskStatus::Completed)
            .count();
        let failed = self
            .completed_status
            .values()
            .filter(|s| **s == OvernightTaskStatus::Failed)
            .count();
        let skipped = self
            .completed_status
            .values()
            .filter(|s| **s == OvernightTaskStatus::Cancelled)
            .count();
        let in_progress = self
            .completed_status
            .values()
            .filter(|s| **s == OvernightTaskStatus::Running)
            .count();
        let pending = total.saturating_sub(completed + failed + skipped + in_progress);

        let overall_progress = if total > 0 {
            (completed + failed + skipped) as f64 / total as f64 * 100.0
        } else {
            0.0
        };

        // 预估剩余时间
        let estimated_remaining = if let Some(start) = self.started_at {
            let elapsed = start.elapsed().as_secs_f64() / 60.0;
            let done = (completed + failed + skipped) as f64;
            if done > 0.0 {
                (elapsed / done) * pending as f64
            } else {
                pending as f64 * 5.0 // 默认每个任务 5 分钟
            }
        } else {
            pending as f64 * 5.0
        };

        let recently_completed: Vec<String> = self
            .completed_status
            .iter()
            .filter(|(_, s)| **s == OvernightTaskStatus::Completed)
            .map(|(id, _)| id.clone())
            .take(5)
            .collect();

        let recently_failed: Vec<(String, String)> = self
            .completed_status
            .iter()
            .filter(|(_, s)| **s == OvernightTaskStatus::Failed)
            .map(|(id, _)| {
                let err = self.completed_results.get(id).cloned().unwrap_or_default();
                (id.clone(), err)
            })
            .take(5)
            .collect();

        let total_batches = if self.config.batch_size > 0 {
            (total as f64 / self.config.batch_size as f64).ceil() as usize
        } else {
            1
        };
        let current_batch = (completed + failed + skipped)
            .checked_div(self.config.batch_size)
            .map_or(1, |q| q + 1);

        CoordinatorProgress {
            total_tasks: total,
            completed,
            in_progress,
            pending,
            failed,
            skipped,
            overall_progress,
            estimated_remaining_minutes: estimated_remaining,
            current_batch: current_batch.min(total_batches),
            total_batches,
            recently_completed,
            recently_failed,
            reported_at: Utc::now().to_rfc3339(),
        }
    }

    /// 聚合结果
    pub fn aggregate_results(&self) -> String {
        let completed: Vec<&String> = self
            .completed_status
            .iter()
            .filter(|(_, s)| **s == OvernightTaskStatus::Completed)
            .map(|(id, _)| id)
            .collect();

        let mut report = String::new();
        report.push_str(&format!(
            "# Overnight 执行报告\n\n**执行时间**: {}\n**总任务数**: {}\n**成功**: {}\n**失败**: {}\n**跳过**: {}\n\n",
            Utc::now().format("%Y-%m-%d %H:%M:%S"),
            self.total_tasks(),
            self.completed_status.values().filter(|s| **s == OvernightTaskStatus::Completed).count(),
            self.completed_status.values().filter(|s| **s == OvernightTaskStatus::Failed).count(),
            self.completed_status.values().filter(|s| **s == OvernightTaskStatus::Cancelled).count(),
        ));

        match self.config.aggregation_mode {
            AggregationMode::Summary => {
                report.push_str("## 已完成任务\n\n");
                for id in &completed {
                    if let Some(result) = self.completed_results.get(*id) {
                        // 只取前 200 字符作为摘要
                        // 注意：原代码 `&result[..200]` 是字节切片，含中文/emoji 时
                        // 第 200 字节可能落在多字节 UTF-8 字符中间导致 panic。
                        // 改用 chars() 按字符切片，安全且符合"前 200 字符"语义。
                        let summary = if result.chars().count() > 200 {
                            let truncated: String = result.chars().take(200).collect();
                            format!("{}...", truncated)
                        } else {
                            result.clone()
                        };
                        report.push_str(&format!("- **{}**: {}\n", id, summary));
                    }
                }
            }
            AggregationMode::Full => {
                report.push_str("## 详细结果\n\n");
                for id in &completed {
                    if let Some(result) = self.completed_results.get(*id) {
                        report.push_str(&format!("### {}\n\n{}\n\n", id, result));
                    }
                }
            }
            AggregationMode::Merged => {
                report.push_str("## 合并结果\n\n");
                let mut all_results = String::new();
                for id in &completed {
                    if let Some(result) = self.completed_results.get(*id) {
                        all_results.push_str(result);
                        all_results.push_str("\n\n");
                    }
                }
                report.push_str(&all_results);
            }
            AggregationMode::ErrorsOnly => {
                report.push_str("## 失败任务\n\n");
                for (id, status) in &self.completed_status {
                    if *status == OvernightTaskStatus::Failed {
                        if let Some(error) = self.completed_results.get(id) {
                            report.push_str(&format!("- **{}**: {}\n", id, error));
                        }
                    }
                }
            }
        }

        report
    }

    /// 总任务数
    pub fn total_tasks(&self) -> usize {
        self.task_cards.len() + self.completed_status.len()
    }

    /// 待处理任务数
    pub fn pending_count(&self) -> usize {
        self.task_cards.len()
    }

    /// 是否所有任务已完成
    pub fn is_all_done(&self) -> bool {
        self.task_cards.is_empty()
    }

    /// 获取任务卡片
    pub fn get_card(&self, task_id: &str) -> Option<&OvernightTaskCard> {
        self.task_cards.iter().find(|c| c.task.id == task_id)
    }

    /// 获取任务卡片（可变）
    pub fn get_card_mut(&mut self, task_id: &str) -> Option<&mut OvernightTaskCard> {
        self.task_cards.iter_mut().find(|c| c.task.id == task_id)
    }

    /// 开始执行
    pub fn start(&mut self) {
        self.started_at = Some(Instant::now());
        info!("任务协调器已启动，待处理任务: {}", self.task_cards.len());
    }

    /// 获取所有任务卡片
    pub fn all_cards(&self) -> &VecDeque<OvernightTaskCard> {
        &self.task_cards
    }

    /// 获取已完成状态
    pub fn completed_status_map(&self) -> &HashMap<String, OvernightTaskStatus> {
        &self.completed_status
    }

    /// 获取已完成结果
    pub fn completed_results_map(&self) -> &HashMap<String, String> {
        &self.completed_results
    }
}

// =============================================================================
// 任务执行器 trait
// =============================================================================

/// Overnight 任务执行器接口
///
/// 通过此 trait 将任务执行逻辑与 OvernightManager 解耦。
/// 使用者实现此 trait 来注入 Agent 执行逻辑。
pub trait OvernightTaskExecutor: Send + Sync + 'static {
    /// 执行一个任务
    ///
    /// # 参数
    /// - `task`: 待执行的任务引用
    ///
    /// # 返回
    /// - `Ok(String)`: 任务执行成功，返回结果文本
    /// - `Err(String)`: 任务执行失败，返回错误描述
    fn execute(&self, task: &OvernightTask) -> Result<String, String>;
}

// =============================================================================
// Overnight 管理器
// =============================================================================

/// Overnight 管理器
///
/// 管理任务队列、调度、并发控制、状态转换等。
///
/// # 内部状态共享设计
///
/// 后台调度循环是一个 `'static` 的 tokio 任务，必须与外部句柄共享同一个
/// 管理器实例，因此把全部可变状态放入 [`OvernightManagerInner`]，由
/// `Arc<Mutex<..>>` 管理；`OvernightManager` 只是持有该 Arc 的轻量句柄。
///
/// 该共享设计同时修复了原实现的缺陷：
/// - 调度循环此前硬编码 `global_overnight_manager()`，无论对哪个实例调用
///   `start()`，循环都作用于全局单例，导致提交到局部实例的任务永不被调度。
///   现改为把本实例的 inner 传给循环，使其与提交任务的实例严格一致。
/// - 真实任务句柄此前从不写入 `running_tasks`，导致 `cancel_task` /
///   `get_task_status` / `get_stats().currently_running` 全部失效。现由循环把
///   真实句柄写入 `running_tasks`，由实例统一管理。
pub struct OvernightManager {
    inner: Arc<Mutex<OvernightManagerInner>>,
}

/// Overnight 管理器内部状态
struct OvernightManagerInner {
    /// 配置
    config: OvernightConfig,
    /// 待执行任务队列（按优先级排序）
    pending_tasks: BinaryHeap<PriorityTask>,
    /// 运行中任务（真实任务句柄）
    running_tasks: HashMap<String, JoinHandle<()>>,
    /// 已完成任务
    completed_tasks: Vec<OvernightTask>,
    /// 当前状态
    state: OvernightState,
    /// 状态变更时间
    state_changed_at: Instant,
    /// 启动时间
    started_at: Option<Instant>,
    /// 取消令牌
    cancel_token: Option<CancellationToken>,
    /// 后台调度循环句柄
    dispatch_handle: Option<JoinHandle<()>>,
    /// 统计计数
    total_submitted: u64,
    total_completed: u64,
    total_failed: u64,
    /// 任务执行器
    executor: Option<Arc<dyn OvernightTaskExecutor>>,
}

impl OvernightManager {
    /// 创建管理器
    pub fn new(config: OvernightConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(OvernightManagerInner {
                config,
                pending_tasks: BinaryHeap::new(),
                running_tasks: HashMap::new(),
                completed_tasks: Vec::new(),
                state: OvernightState::Idle,
                state_changed_at: Instant::now(),
                started_at: None,
                cancel_token: None,
                dispatch_handle: None,
                total_submitted: 0,
                total_completed: 0,
                total_failed: 0,
                executor: None,
            })),
        }
    }

    /// 获取内部共享状态
    fn lock_inner(&self) -> MutexGuard<'_, OvernightManagerInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 设置任务执行器
    pub fn set_executor(&mut self, executor: Arc<dyn OvernightTaskExecutor>) {
        self.lock_inner().executor = Some(executor);
    }

    // ── 生命周期管理 ──

    /// 启动 Overnight 模式
    ///
    /// 在后台 tokio 任务中启动任务调度循环。
    ///
    /// R13-OMN-003 修复：调度循环被传入本实例的共享内部状态（而非全局单例），
    /// 使提交到本实例的任务真正被本实例的循环调度执行。
    pub fn start(&mut self) -> CoreResult<()> {
        let mut inner = self.lock_inner();
        if inner.state == OvernightState::Running {
            return Err(CoreError::SessionError(
                "Overnight 模式已在运行中".to_string(),
            ));
        }

        let cancel_token = CancellationToken::new();
        let child_token = cancel_token.clone();
        inner.cancel_token = Some(cancel_token);

        inner.transition_to(OvernightState::Running);
        inner.started_at = Some(Instant::now());

        let config = inner.config.clone();
        let executor = inner
            .executor
            .clone()
            .ok_or_else(|| CoreError::SessionError("未设置任务执行器".to_string()))?;

        info!(
            "Overnight 模式已启动: max_concurrent={}",
            config.max_concurrent_tasks
        );

        // 在后台 task 中运行调度循环，并共享本实例的 inner 状态
        let mgr = Arc::clone(&self.inner);
        let dispatch_handle = tokio::spawn(async move {
            run_dispatch_loop(config, executor, child_token, mgr).await;
        });

        inner.dispatch_handle = Some(dispatch_handle);

        Ok(())
    }

    /// 停止 Overnight 模式
    pub fn stop(&mut self) -> CoreResult<()> {
        let mut inner = self.lock_inner();
        if inner.state != OvernightState::Running
            && inner.state != OvernightState::Paused
            && inner.state != OvernightState::Sleeping
        {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下停止",
                inner.state
            )));
        }

        info!("正在停止 Overnight 模式...");

        // 发送取消信号
        if let Some(token) = inner.cancel_token.take() {
            token.cancel();
        }

        // 中止调度循环
        if let Some(handle) = inner.dispatch_handle.take() {
            handle.abort();
        }

        // 将所有运行中的任务中止
        for (task_id, handle) in inner.running_tasks.drain() {
            debug!("中止运行中任务: {}", task_id);
            handle.abort();
        }

        inner.transition_to(OvernightState::Stopped);
        inner.started_at = None;

        info!("Overnight 模式已停止");
        Ok(())
    }

    /// 暂停
    pub fn pause(&mut self) -> CoreResult<()> {
        let mut inner = self.lock_inner();
        if inner.state != OvernightState::Running {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下暂停",
                inner.state
            )));
        }
        inner.transition_to(OvernightState::Paused);
        info!("Overnight 模式已暂停");
        Ok(())
    }

    /// 恢复
    pub fn resume(&mut self) -> CoreResult<()> {
        let mut inner = self.lock_inner();
        if inner.state != OvernightState::Paused && inner.state != OvernightState::Sleeping {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下恢复",
                inner.state
            )));
        }
        inner.transition_to(OvernightState::Running);
        info!("Overnight 模式已恢复");
        Ok(())
    }

    // ── 任务管理 ──

    /// 提交任务
    ///
    /// # 返回
    /// 任务 ID
    pub fn submit_task(&mut self, task: OvernightTask) -> CoreResult<String> {
        let mut inner = self.lock_inner();
        if inner.pending_tasks.len() >= inner.config.max_queue_size {
            return Err(CoreError::SessionError(format!(
                "任务队列已满（容量: {}）",
                inner.config.max_queue_size
            )));
        }

        let task_id = task.id.clone();
        info!(
            "任务已提交: id={}, name={}, priority={}",
            task_id, task.name, task.priority
        );

        inner.pending_tasks.push(PriorityTask::new(task));
        inner.total_submitted += 1;

        // 如果处于休眠状态，唤醒
        if inner.state == OvernightState::Sleeping {
            inner.transition_to(OvernightState::Running);
        }

        Ok(task_id)
    }

    /// 取消任务
    pub fn cancel_task(&mut self, task_id: &str) -> CoreResult<()> {
        let mut inner = self.lock_inner();
        // 检查运行中的任务
        if let Some(handle) = inner.running_tasks.remove(task_id) {
            handle.abort();
            info!("已取消运行中任务: {}", task_id);
            inner.record_task_cancelled(task_id);
            return Ok(());
        }

        // 检查待执行队列中的任务
        // BinaryHeap 不支持按 id 移除，需要重建
        let old_queue = std::mem::take(&mut inner.pending_tasks);
        let mut found = false;
        for pt in old_queue {
            if pt.task.id == task_id {
                info!("已取消待执行任务: {}", task_id);
                found = true;
            } else {
                inner.pending_tasks.push(pt);
            }
        }

        if found {
            Ok(())
        } else {
            Err(CoreError::SessionError(format!("未找到任务: {}", task_id)))
        }
    }

    /// 获取任务状态
    pub fn get_task_status(&self, task_id: &str) -> Option<OvernightTaskStatus> {
        let inner = self.lock_inner();
        if inner.running_tasks.contains_key(task_id) {
            return Some(OvernightTaskStatus::Running);
        }

        for pt in &inner.pending_tasks {
            if pt.task.id == task_id {
                return Some(pt.task.status);
            }
        }

        for task in &inner.completed_tasks {
            if task.id == task_id {
                return Some(task.status);
            }
        }

        None
    }

    /// 列出所有任务
    pub fn list_tasks(&self) -> Vec<OvernightTask> {
        let inner = self.lock_inner();
        let mut tasks: Vec<OvernightTask> = Vec::new();

        for pt in &inner.pending_tasks {
            tasks.push(pt.task.clone());
        }

        for task in &inner.completed_tasks {
            tasks.push(task.clone());
        }

        tasks
    }

    /// 获取当前状态
    pub fn get_state(&self) -> OvernightState {
        self.lock_inner().state
    }

    /// 获取统计信息
    pub fn get_stats(&self) -> OvernightStats {
        let inner = self.lock_inner();
        let uptime_secs = inner.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0);

        OvernightStats {
            total_submitted: inner.total_submitted,
            total_completed: inner.total_completed,
            total_failed: inner.total_failed,
            currently_running: inner.running_tasks.len(),
            queue_size: inner.pending_tasks.len(),
            uptime_secs,
            state: inner.state.to_string(),
        }
    }
}

impl OvernightManagerInner {
    // ── 内部方法（作用于共享的 Inner 状态） ──

    /// 状态转换
    fn transition_to(&mut self, new_state: OvernightState) {
        let old_state = self.state;
        self.state = new_state;
        self.state_changed_at = Instant::now();
        debug!("Overnight 状态变更: {:?} -> {:?}", old_state, new_state);
    }

    /// 记录任务取消
    fn record_task_cancelled(&mut self, task_id: &str) {
        if let Some(task) = self.completed_tasks.iter_mut().find(|t| t.id == task_id) {
            task.status = OvernightTaskStatus::Cancelled;
        }
    }

    /// 记录任务结果
    ///
    /// R13-OMN-002 修复：原实现仅接收 task_id，constructed 的 completed_task
    /// 丢失 name/prompt/priority/session_id/tags/working_dir 等元数据，
    /// 导致持久化到 results_dir 的完成记录及 list_tasks() 中任务身份不可辨识。
    /// 改为接收原始任务以保留全部元数据。
    fn record_task_result(
        &mut self,
        task: &OvernightTask,
        status: OvernightTaskStatus,
        result: Option<String>,
        error: Option<String>,
    ) {
        let now = Utc::now().to_rfc3339();
        let completed_task = OvernightTask {
            id: task.id.clone(),
            name: task.name.clone(),
            prompt: task.prompt.clone(),
            priority: task.priority,
            status,
            created_at: task.created_at.clone(),
            started_at: task.started_at.clone(),
            completed_at: Some(now),
            result,
            error,
            working_dir: task.working_dir.clone(),
            session_id: task.session_id.clone(),
            tags: task.tags.clone(),
        };
        self.completed_tasks.push(completed_task);

        const MAX_COMPLETED: usize = 1000;
        if self.completed_tasks.len() > MAX_COMPLETED {
            let excess = self.completed_tasks.len() - MAX_COMPLETED;
            self.completed_tasks.drain(0..excess);
        }

        self.persist_task_result(&task.id);
    }

    /// 持久化任务结果到文件
    fn persist_task_result(&self, task_id: &str) {
        let results_dir = match &self.config.results_dir {
            Some(dir) => dir.clone(),
            None => return,
        };

        let task = match self.completed_tasks.iter().find(|t| t.id == task_id) {
            Some(t) => t,
            None => return,
        };

        let file_path =
            std::path::PathBuf::from(&results_dir).join(format!("overnight_task_{}.json", task_id));

        if let Some(parent) = file_path.parent() {
            if !parent.exists() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!("创建结果目录失败: {}", e);
                    return;
                }
            }
        }

        match serde_json::to_string_pretty(task) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&file_path, &json) {
                    warn!("持久化任务结果失败: {} - {}", task_id, e);
                } else {
                    debug!("任务结果已持久化: {}", file_path.display());
                }
            }
            Err(e) => {
                warn!("序列化任务结果失败: {}", e);
            }
        }
    }
}

// =============================================================================
// 调度循环
// =============================================================================

/// 后台调度循环
///
/// 接收本实例共享的内部状态 `mgr`，因此作用于启动它的那个管理器实例，
/// 而非全局单例（R13-OMN-003 修复）。
///
/// 运行中任务的真实句柄统一写入 `mgr.running_tasks`，使 `cancel_task` /
/// `get_task_status` / `get_stats().currently_running` 得以正常工作。
async fn run_dispatch_loop(
    config: OvernightConfig,
    executor: Arc<dyn OvernightTaskExecutor>,
    cancel_token: CancellationToken,
    mgr: Arc<Mutex<OvernightManagerInner>>,
) {
    info!("Overnight 调度循环已启动");

    let mut tick_interval = tokio::time::interval(Duration::from_secs(1));
    tick_interval.tick().await;

    let mut last_activity = Instant::now();

    loop {
        tokio::select! {
            _ = cancel_token.cancelled() => {
                info!("收到取消信号，调度循环退出");
                let mut inner = mgr.lock().unwrap_or_else(|e| e.into_inner());
                for (id, handle) in inner.running_tasks.drain() {
                    debug!("取消活跃任务: {}", id);
                    handle.abort();
                }
                return;
            }
            _ = tick_interval.tick() => {
                let mut inner = mgr.lock().unwrap_or_else(|e| e.into_inner());

                // 清理已结束任务的句柄
                inner.running_tasks.retain(|id, handle| {
                    if handle.is_finished() {
                        debug!("任务已完成: {}", id);
                        false
                    } else {
                        true
                    }
                });

                let max_concurrent = config.max_concurrent_tasks;
                let available_slots = max_concurrent.saturating_sub(inner.running_tasks.len());

                if available_slots > 0 {
                    for _ in 0..available_slots {
                        let task = inner.pending_tasks.pop();
                        match task {
                            Some(pt) => {
                                let task_name = pt.task.name.clone();
                                let task_priority = pt.task.priority;
                                let task_id_for_handle = pt.task.id.clone();
                                info!(
                                    "开始执行任务: id={}, name={}, priority={}",
                                    task_id_for_handle, task_name, task_priority
                                );

                                let exec = executor.clone();
                                let mgr_for_task = Arc::clone(&mgr);
                                let task_clone = pt.task.clone();
                                // 单独克隆一份用于记录完成记录（task_clone 会被移入 execute_task）
                                let record_task = pt.task.clone();
                                let max_duration = Duration::from_secs(config.max_task_duration_secs);
                                let task_id_clone = task_id_for_handle.clone();

                                let handle = tokio::spawn(async move {
                                    let result = tokio::time::timeout(
                                        max_duration,
                                        execute_task(task_clone, exec),
                                    )
                                    .await;

                                    let (finished_task_id, task_result) = match result {
                                        Ok(r) => r,
                                        Err(_elapsed) => {
                                            error!("任务执行超时: {}", task_id_clone);
                                            (
                                                task_id_clone,
                                                Err("任务执行超时".to_string()),
                                            )
                                        }
                                    };

                                    let mut inner = mgr_for_task
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    // 从运行中句柄表移除自身
                                    inner.running_tasks.remove(&finished_task_id);

                                    match task_result {
                                        Ok(output) => {
                                            info!("任务完成: {}", finished_task_id);
                                            inner.total_completed += 1;
                                            inner.record_task_result(
                                                &record_task,
                                                OvernightTaskStatus::Completed,
                                                Some(output),
                                                None,
                                            );
                                        }
                                        Err(err) => {
                                            warn!("任务失败: {} - {}", finished_task_id, err);
                                            inner.total_failed += 1;
                                            inner.record_task_result(
                                                &record_task,
                                                OvernightTaskStatus::Failed,
                                                None,
                                                Some(err),
                                            );
                                        }
                                    }
                                });

                                inner.running_tasks.insert(task_id_for_handle, handle);
                                last_activity = Instant::now();
                            }
                            None => break,
                        }
                    }
                }

                let is_idle = inner.running_tasks.is_empty() && inner.pending_tasks.is_empty();
                if is_idle {
                    let idle_duration = last_activity.elapsed().as_secs();
                    if idle_duration >= config.idle_timeout_secs
                        && inner.state == OvernightState::Running
                    {
                        inner.transition_to(OvernightState::Sleeping);
                        info!(
                            "Overnight 进入休眠状态（空闲 {} 秒）",
                            idle_duration
                        );
                    }
                }
            }
        }
    }
}

/// 执行单个任务
async fn execute_task(
    task: OvernightTask,
    executor: Arc<dyn OvernightTaskExecutor>,
) -> (String, Result<String, String>) {
    let task_id = task.id.clone();
    let task_ref = task.clone();
    let result = tokio::task::spawn_blocking(move || executor.execute(&task_ref)).await;

    match result {
        Ok(inner) => (task_id, inner),
        Err(e) => {
            let err_msg = format!("任务执行 panic: {}", e);
            error!("{}", err_msg);
            (task_id, Err(err_msg))
        }
    }
}

// =============================================================================
// 全局单例
// =============================================================================

/// 全局 Overnight 管理器
static OVERNIGHT_MANAGER: OnceLock<Mutex<OvernightManager>> = OnceLock::new();

/// 获取全局 Overnight 管理器
///
/// 首次调用时使用默认配置初始化。
pub fn global_overnight_manager() -> &'static Mutex<OvernightManager> {
    OVERNIGHT_MANAGER.get_or_init(|| Mutex::new(OvernightManager::new(OvernightConfig::default())))
}

/// 初始化全局 Overnight 管理器
///
/// 在使用前调用，设置自定义配置。
pub fn init_overnight_manager(config: OvernightConfig) {
    let executor_set = config.enabled;
    OVERNIGHT_MANAGER.get_or_init(|| Mutex::new(OvernightManager::new(config)));
    if executor_set {
        info!("全局 Overnight 管理器已初始化（配置已启用）");
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockExecutor {
        should_succeed: AtomicBool,
    }

    impl MockExecutor {
        fn new(succeed: bool) -> Self {
            Self {
                should_succeed: AtomicBool::new(succeed),
            }
        }
    }

    impl OvernightTaskExecutor for MockExecutor {
        fn execute(&self, _task: &OvernightTask) -> Result<String, String> {
            if self.should_succeed.load(Ordering::SeqCst) {
                Ok("Mock 任务执行成功".to_string())
            } else {
                Err("Mock 任务执行失败".to_string())
            }
        }
    }

    fn create_test_config() -> OvernightConfig {
        OvernightConfig {
            enabled: true,
            max_concurrent_tasks: 2,
            max_task_duration_secs: 10,
            idle_timeout_secs: 2,
            auto_start_on_idle: false,
            max_queue_size: 10,
            results_dir: None,
            notify_on_completion: false,
        }
    }

    #[test]
    fn test_overnight_config_default() {
        let config = OvernightConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.max_concurrent_tasks, 1);
        assert_eq!(config.max_task_duration_secs, 3600);
        assert_eq!(config.idle_timeout_secs, 300);
        assert_eq!(config.max_queue_size, 100);
    }

    #[test]
    fn test_overnight_task_new() {
        let task = OvernightTask::new("测试任务", "执行测试", 5);
        assert_eq!(task.name, "测试任务");
        assert_eq!(task.prompt, "执行测试");
        assert_eq!(task.priority, 5);
        assert_eq!(task.status, OvernightTaskStatus::Pending);
        assert!(!task.id.is_empty());
        assert!(task.tags.is_empty());
    }

    #[test]
    fn test_overnight_task_priority_clamp() {
        let task = OvernightTask::new("高优先级", "test", 15);
        assert_eq!(task.priority, 10);

        let task = OvernightTask::new("低优先级", "test", 0);
        assert_eq!(task.priority, 1);
    }

    #[test]
    fn test_overnight_task_builder() {
        let task = OvernightTask::new("构建任务", "test", 5)
            .with_working_dir("/tmp/test")
            .with_session_id("session-123")
            .with_tags(vec!["紧急".to_string(), "重构".to_string()]);

        assert_eq!(task.working_dir, Some("/tmp/test".to_string()));
        assert_eq!(task.session_id, Some("session-123".to_string()));
        assert_eq!(task.tags.len(), 2);
    }

    #[test]
    fn test_overnight_task_status_display() {
        assert_eq!(OvernightTaskStatus::Pending.to_string(), "等待中");
        assert_eq!(OvernightTaskStatus::Running.to_string(), "执行中");
        assert_eq!(OvernightTaskStatus::Completed.to_string(), "已完成");
        assert_eq!(OvernightTaskStatus::Failed.to_string(), "失败");
        assert_eq!(OvernightTaskStatus::Cancelled.to_string(), "已取消");
        assert_eq!(OvernightTaskStatus::Paused.to_string(), "已暂停");
    }

    #[test]
    fn test_overnight_state_display() {
        assert_eq!(OvernightState::Idle.to_string(), "空闲");
        assert_eq!(OvernightState::Running.to_string(), "运行中");
        assert_eq!(OvernightState::Paused.to_string(), "已暂停");
        assert_eq!(OvernightState::Stopped.to_string(), "已停止");
        assert_eq!(OvernightState::Sleeping.to_string(), "休眠中");
    }

    #[test]
    fn test_priority_task_ordering() {
        let t1 = PriorityTask::new(OvernightTask::new("低", "test", 1));
        let t5 = PriorityTask::new(OvernightTask::new("中", "test", 5));
        let t10 = PriorityTask::new(OvernightTask::new("高", "test", 10));

        let mut heap = BinaryHeap::new();
        heap.push(t1);
        heap.push(t5);
        heap.push(t10);

        assert_eq!(heap.pop().unwrap().task.priority, 10);
        assert_eq!(heap.pop().unwrap().task.priority, 5);
        assert_eq!(heap.pop().unwrap().task.priority, 1);
    }

    #[test]
    fn test_manager_new() {
        let config = create_test_config();
        let manager = OvernightManager::new(config);
        assert_eq!(manager.get_state(), OvernightState::Idle);
        let stats = manager.get_stats();
        assert_eq!(stats.total_submitted, 0);
        assert_eq!(stats.total_completed, 0);
        assert_eq!(stats.total_failed, 0);
        assert_eq!(stats.queue_size, 0);
    }

    #[test]
    fn test_submit_task() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        let task = OvernightTask::new("测试", "test", 5);
        let id = manager.submit_task(task).unwrap();
        assert!(!id.is_empty());

        let stats = manager.get_stats();
        assert_eq!(stats.total_submitted, 1);
        assert_eq!(stats.queue_size, 1);
    }

    #[test]
    fn test_submit_task_queue_full() {
        let mut config = create_test_config();
        config.max_queue_size = 2;
        let mut manager = OvernightManager::new(config);

        manager
            .submit_task(OvernightTask::new("t1", "test", 1))
            .unwrap();
        manager
            .submit_task(OvernightTask::new("t2", "test", 1))
            .unwrap();
        let result = manager.submit_task(OvernightTask::new("t3", "test", 1));
        assert!(result.is_err());
    }

    #[test]
    fn test_get_task_status() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        let task = OvernightTask::new("查询任务", "test", 5);
        let id = task.id.clone();
        manager.submit_task(task).unwrap();

        let status = manager.get_task_status(&id);
        assert_eq!(status, Some(OvernightTaskStatus::Pending));
    }

    #[test]
    fn test_get_task_status_not_found() {
        let config = create_test_config();
        let manager = OvernightManager::new(config);
        assert_eq!(manager.get_task_status("nonexistent"), None);
    }

    #[test]
    fn test_cancel_task_pending() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        let task = OvernightTask::new("取消测试", "test", 5);
        let id = task.id.clone();
        manager.submit_task(task).unwrap();

        assert!(manager.cancel_task(&id).is_ok());
        assert_eq!(manager.get_task_status(&id), None);
        assert_eq!(manager.get_stats().queue_size, 0);
    }

    #[test]
    fn test_cancel_task_not_found() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        assert!(manager.cancel_task("nonexistent").is_err());
    }

    #[test]
    fn test_list_tasks() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        let t1 = OvernightTask::new("任务A", "test", 5);
        let t2 = OvernightTask::new("任务B", "test", 3);
        manager.submit_task(t1).unwrap();
        manager.submit_task(t2).unwrap();

        let tasks = manager.list_tasks();
        assert_eq!(tasks.len(), 2);
    }

    #[test]
    fn test_pause_idle() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        assert_eq!(manager.get_state(), OvernightState::Idle);
        assert!(manager.pause().is_err());
    }

    #[test]
    fn test_stop_when_idle() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        assert!(manager.stop().is_err());
    }

    #[test]
    fn test_get_stats() {
        let config = create_test_config();
        let manager = OvernightManager::new(config);
        let stats = manager.get_stats();
        assert_eq!(stats.state, "空闲");
        assert_eq!(stats.currently_running, 0);
    }

    #[test]
    fn test_overnight_stats_serialization() {
        let stats = OvernightStats {
            total_submitted: 10,
            total_completed: 8,
            total_failed: 2,
            currently_running: 1,
            queue_size: 5,
            uptime_secs: 3600,
            state: "运行中".to_string(),
        };

        let json = serde_json::to_string(&stats).unwrap();
        let deserialized: OvernightStats = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.total_submitted, 10);
        assert_eq!(deserialized.total_completed, 8);
        assert_eq!(deserialized.total_failed, 2);
    }

    #[test]
    fn test_overnight_config_serialization() {
        let config = OvernightConfig {
            enabled: true,
            max_concurrent_tasks: 4,
            max_task_duration_secs: 7200,
            idle_timeout_secs: 600,
            auto_start_on_idle: true,
            max_queue_size: 50,
            results_dir: Some("/tmp/results".to_string()),
            notify_on_completion: true,
        };

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: OvernightConfig = serde_json::from_str(&json).unwrap();
        assert!(deserialized.enabled);
        assert_eq!(deserialized.max_concurrent_tasks, 4);
        assert_eq!(deserialized.results_dir, Some("/tmp/results".to_string()));
    }

    #[tokio::test]
    async fn test_start_and_submit_task() {
        let config = OvernightConfig {
            enabled: true,
            max_concurrent_tasks: 1,
            max_task_duration_secs: 10,
            idle_timeout_secs: 60,
            auto_start_on_idle: false,
            max_queue_size: 10,
            results_dir: None,
            notify_on_completion: false,
        };

        let executor = Arc::new(MockExecutor::new(true));
        let mut manager = OvernightManager::new(config);
        manager.set_executor(executor);

        let task = OvernightTask::new("集成测试任务", "test", 10);
        let _task_id = manager.submit_task(task).unwrap();

        manager.start().unwrap();

        tokio::time::sleep(Duration::from_millis(500)).await;

        manager.stop().unwrap();

        let stats = manager.get_stats();
        assert_eq!(stats.total_submitted, 1);
    }

    #[tokio::test]
    async fn test_start_without_executor_fails() {
        let config = create_test_config();
        let mut manager = OvernightManager::new(config);
        assert!(manager.start().is_err());
    }

    #[tokio::test]
    async fn test_double_start_fails() {
        let config = create_test_config();
        let executor = Arc::new(MockExecutor::new(true));
        let mut manager = OvernightManager::new(config);
        manager.set_executor(executor);

        manager.start().unwrap();
        let result = manager.start();
        assert!(result.is_err());

        manager.stop().unwrap();
    }

    /// R13-OMN-003 回归：调度循环必须作用于启动它的局部实例，而非全局单例。
    ///
    /// 若循环仍硬编码 global_overnight_manager()，本测试提交的任务将永远
    /// 不会被执行（total_completed 保持 0）。同时验证真实句柄进入 running_tasks
    /// 后，运行中任务状态可被查询。
    #[tokio::test]
    async fn test_local_instance_loop_executes_its_own_tasks() {
        let config = OvernightConfig {
            enabled: true,
            max_concurrent_tasks: 1,
            max_task_duration_secs: 10,
            idle_timeout_secs: 60,
            auto_start_on_idle: false,
            max_queue_size: 10,
            results_dir: None,
            notify_on_completion: false,
        };
        let executor = Arc::new(MockExecutor::new(true));
        let mut manager = OvernightManager::new(config);
        manager.set_executor(executor);

        let task = OvernightTask::new("局部实例任务", "test", 10);
        let task_id = manager.submit_task(task).unwrap();
        // 尚未启动时任务应处于待执行状态
        assert_eq!(
            manager.get_task_status(&task_id),
            Some(OvernightTaskStatus::Pending)
        );

        manager.start().unwrap();

        // 轮询等待任务被本实例的循环真正执行，最多 5 秒（避免高负载下固定 sleep 竞态）
        let completed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.get_stats().total_completed >= 1 {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;

        assert!(
            matches!(completed, Ok(true)),
            "局部实例的调度循环应已执行它自己队列中的任务"
        );
        let stats = manager.get_stats();
        assert_eq!(stats.total_completed, 1);
        // 任务完成后不应再处于 Running
        assert_ne!(
            manager.get_task_status(&task_id),
            Some(OvernightTaskStatus::Running)
        );

        manager.stop().unwrap();
    }

    #[test]
    fn test_global_manager() {
        let mgr = global_overnight_manager();
        let state = mgr.lock().unwrap_or_else(|e| e.into_inner()).get_state();
        assert_eq!(state, OvernightState::Idle);
    }

    // ── Task Card 测试 ──

    #[test]
    fn test_task_card_from_task() {
        let task = OvernightTask::new("测试任务", "测试内容", 5);
        let card = OvernightTaskCard::from_task(task);
        assert_eq!(card.task.name, "测试任务");
        assert_eq!(card.retry_count, 0);
        assert_eq!(card.progress, 0);
        assert!(card.dependencies.is_empty());
        assert_eq!(card.task_type, OvernightTaskType::General);
    }

    #[test]
    fn test_task_card_builder() {
        let task = OvernightTask::new("构建任务", "test", 5);
        let card = OvernightTaskCard::from_task(task)
            .with_dependency("dep-1", TaskDependencyType::Hard, false)
            .with_dependency("dep-2", TaskDependencyType::Soft, true)
            .with_estimate(TaskEstimate {
                estimated_minutes: 10,
                estimated_tokens: 2000,
                estimated_tool_calls: 8,
                confidence: 0.8,
            })
            .with_type(OvernightTaskType::CodeReview)
            .parallelizable()
            .with_group("review-group");

        assert_eq!(card.dependencies.len(), 2);
        assert_eq!(card.estimate.as_ref().unwrap().estimated_minutes, 10);
        assert_eq!(card.task_type, OvernightTaskType::CodeReview);
        assert!(card.parallelizable);
        assert_eq!(card.group, Some("review-group".to_string()));
    }

    #[test]
    fn test_hard_dependencies_satisfied() {
        let task = OvernightTask::new("依赖测试", "test", 5);
        let card = OvernightTaskCard::from_task(task)
            .with_dependency("dep-hard", TaskDependencyType::Hard, false)
            .with_dependency("dep-data", TaskDependencyType::Data, false);

        // 依赖未满足
        let empty = HashMap::new();
        assert!(!card.hard_dependencies_satisfied(&empty));

        // 依赖已满足
        let mut completed = HashMap::new();
        completed.insert("dep-hard".to_string(), OvernightTaskStatus::Completed);
        completed.insert("dep-data".to_string(), OvernightTaskStatus::Completed);
        assert!(card.hard_dependencies_satisfied(&completed));
    }

    #[test]
    fn test_hard_dependencies_optional() {
        let task = OvernightTask::new("可选依赖", "test", 5);
        let card = OvernightTaskCard::from_task(task).with_dependency(
            "dep-optional",
            TaskDependencyType::Hard,
            true,
        );

        // 可选依赖未满足不阻塞
        let empty = HashMap::new();
        assert!(card.hard_dependencies_satisfied(&empty));
    }

    #[test]
    fn test_soft_dependency_not_blocking() {
        let task = OvernightTask::new("软依赖", "test", 5);
        let card = OvernightTaskCard::from_task(task).with_dependency(
            "dep-soft",
            TaskDependencyType::Soft,
            false,
        );

        let empty = HashMap::new();
        assert!(card.hard_dependencies_satisfied(&empty));
    }

    #[test]
    fn test_should_retry() {
        let task = OvernightTask::new("重试测试", "test", 5);
        let card = OvernightTaskCard::from_task(task);

        // 匹配到可重试的错误
        assert!(card.should_retry("request timeout"));
        assert!(card.should_retry("rate limit exceeded"));
        assert!(card.should_retry("temporary failure"));

        // 不匹配
        assert!(!card.should_retry("permission denied"));
        assert!(!card.should_retry("file not found"));
    }

    #[test]
    fn test_should_retry_max_exceeded() {
        let task = OvernightTask::new("重试上限", "test", 5);
        let mut card = OvernightTaskCard::from_task(task);
        card.retry_count = 3; // 已达最大重试次数

        assert!(!card.should_retry("timeout"));
    }

    #[test]
    fn test_next_retry_delay() {
        let task = OvernightTask::new("退避测试", "test", 5);
        let card = OvernightTaskCard::from_task(task);

        // 第0次重试：30s
        let delay = card.next_retry_delay();
        assert_eq!(delay.as_secs(), 30);

        // 使用指数退避：30 * 2^1 = 60s
        let mut card2 = OvernightTaskCard::from_task(OvernightTask::new("test", "test", 5));
        card2.retry_count = 1;
        assert_eq!(card2.next_retry_delay().as_secs(), 60);
    }

    #[test]
    fn test_task_log() {
        let task = OvernightTask::new("日志测试", "test", 5);
        let mut card = OvernightTaskCard::from_task(task);
        card.add_log(TaskLogLevel::Info, "开始执行");
        card.add_log(TaskLogLevel::Warn, "警告信息");
        card.add_log(TaskLogLevel::Error, "错误信息");

        assert_eq!(card.execution_log.len(), 3);
        assert_eq!(card.execution_log[0].message, "开始执行");
        assert_eq!(card.execution_log[1].level, TaskLogLevel::Warn);
    }

    #[test]
    fn test_task_type_display() {
        assert_eq!(OvernightTaskType::CodeReview.to_string(), "代码审查");
        assert_eq!(OvernightTaskType::TestGeneration.to_string(), "测试生成");
        assert_eq!(OvernightTaskType::Documentation.to_string(), "文档编写");
        assert_eq!(OvernightTaskType::General.to_string(), "通用任务");
    }

    #[test]
    fn test_task_retry_policy_default() {
        let policy = TaskRetryPolicy::default();
        assert_eq!(policy.max_retries, 3);
        assert_eq!(policy.retry_delay_secs, 30);
        assert!(policy.exponential_backoff);
        assert_eq!(policy.backoff_multiplier, 2.0);
        assert_eq!(policy.max_backoff_secs, 600);
        assert!(!policy.retry_on_patterns.is_empty());
    }

    #[test]
    fn test_task_estimate_default() {
        let estimate = TaskEstimate::default();
        assert_eq!(estimate.estimated_minutes, 5);
        assert_eq!(estimate.estimated_tokens, 1000);
        assert_eq!(estimate.estimated_tool_calls, 5);
        assert_eq!(estimate.confidence, 0.5);
    }

    // ── Preflight 测试 ──

    #[test]
    fn test_preflight_runner_creation() {
        let runner = PreflightRunner::new(std::env::current_dir().unwrap());
        let task = OvernightTask::new("test", "test", 5);
        let card = OvernightTaskCard::from_task(task);
        let result = runner.run(&card);
        assert!(!result.checks.is_empty());
        assert!(!result.executed_at.is_empty());
    }

    #[test]
    fn test_preflight_with_custom_check() {
        let mut runner = PreflightRunner::new(std::env::current_dir().unwrap());
        runner.add_custom_check(|_card| PreflightCheck {
            name: "自定义检查".to_string(),
            category: PreflightCategory::Custom,
            passed: true,
            detail: "通过".to_string(),
            severity: PreflightSeverity::Info,
        });

        let task = OvernightTask::new("test", "test", 5);
        let card = OvernightTaskCard::from_task(task);
        let result = runner.run(&card);
        assert!(result.checks.iter().any(|c| c.name == "自定义检查"));
    }

    #[test]
    fn test_preflight_result_serialization() {
        let result = PreflightResult {
            all_passed: true,
            checks: vec![PreflightCheck {
                name: "测试".to_string(),
                category: PreflightCategory::Environment,
                passed: true,
                detail: "OK".to_string(),
                severity: PreflightSeverity::Info,
            }],
            warnings: vec![],
            errors: vec![],
            executed_at: "2024-01-01T00:00:00Z".to_string(),
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: PreflightResult = serde_json::from_str(&json).unwrap();
        assert!(deserialized.all_passed);
        assert_eq!(deserialized.checks.len(), 1);
    }

    // ── Coordinator 测试 ──

    #[test]
    fn test_coordinator_creation() {
        let config = CoordinatorConfig::default();
        let coordinator = TaskCoordinator::new(config);
        assert_eq!(coordinator.total_tasks(), 0);
        assert!(coordinator.is_all_done());
    }

    #[test]
    fn test_coordinator_add_card() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let task = OvernightTask::new("任务1", "test", 5);
        let card = OvernightTaskCard::from_task(task);
        coordinator.add_card(card);
        assert_eq!(coordinator.total_tasks(), 1);
        assert!(!coordinator.is_all_done());
    }

    #[test]
    fn test_coordinator_mark_completed() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let task = OvernightTask::new("任务1", "test", 5);
        let task_id = task.id.clone();
        let card = OvernightTaskCard::from_task(task);
        coordinator.add_card(card);

        coordinator.mark_completed(&task_id, "成功".to_string());
        assert!(coordinator.is_all_done());
        assert_eq!(coordinator.total_tasks(), 1);
    }

    #[test]
    fn test_coordinator_mark_failed() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let task = OvernightTask::new("任务1", "test", 5);
        let task_id = task.id.clone();
        let card = OvernightTaskCard::from_task(task);
        coordinator.add_card(card);

        coordinator.mark_failed(&task_id, "错误".to_string());
        assert!(coordinator.is_all_done());
    }

    #[test]
    fn test_coordinator_progress() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t1_id = t1.id.clone();
        let t2 = OvernightTask::new("任务2", "test", 3);
        let t2_id = t2.id.clone();
        coordinator.add_card(OvernightTaskCard::from_task(t1));
        coordinator.add_card(OvernightTaskCard::from_task(t2));

        coordinator.mark_completed(&t1_id, "成功".to_string());
        coordinator.mark_failed(&t2_id, "失败".to_string());

        let progress = coordinator.generate_progress();
        assert_eq!(progress.total_tasks, 2);
        assert_eq!(progress.completed, 1);
        assert_eq!(progress.failed, 1);
        assert_eq!(progress.overall_progress, 100.0);
    }

    #[test]
    fn test_coordinator_aggregate_results() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t1_id = t1.id.clone();
        coordinator.add_card(OvernightTaskCard::from_task(t1));

        coordinator.mark_completed(&t1_id, "任务完成".to_string());
        let report = coordinator.aggregate_results();
        assert!(report.contains("Overnight 执行报告"));
        assert!(report.contains("任务完成"));
    }

    #[test]
    fn test_coordinator_next_batch() {
        let config = CoordinatorConfig {
            max_parallel: 2,
            ..Default::default()
        };
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t2 = OvernightTask::new("任务2", "test", 3);
        coordinator.add_card(OvernightTaskCard::from_task(t1).parallelizable());
        coordinator.add_card(OvernightTaskCard::from_task(t2).parallelizable());

        let batch = coordinator.next_batch();
        assert_eq!(batch.len(), 2);
    }

    #[test]
    fn test_coordinator_next_batch_with_dependency() {
        let config = CoordinatorConfig {
            max_parallel: 2,
            ..Default::default()
        };
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t1_id = t1.id.clone();
        let t2 = OvernightTask::new("任务2", "test", 3);

        coordinator.add_card(OvernightTaskCard::from_task(t1).parallelizable());
        coordinator.add_card(
            OvernightTaskCard::from_task(t2)
                .with_dependency(&t1_id, TaskDependencyType::Hard, false)
                .parallelizable(),
        );

        // 第一批只有 t1（t2 依赖 t1）
        let batch = coordinator.next_batch();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].task.name, "任务1");
    }

    #[test]
    fn test_coordinator_mark_skipped() {
        let config = CoordinatorConfig::default();
        let mut coordinator = TaskCoordinator::new(config);
        let task = OvernightTask::new("任务1", "test", 5);
        let task_id = task.id.clone();
        coordinator.add_card(OvernightTaskCard::from_task(task));

        coordinator.mark_skipped(&task_id);
        assert!(coordinator.is_all_done());
    }

    #[test]
    fn test_aggregation_mode_summary() {
        let config = CoordinatorConfig {
            aggregation_mode: AggregationMode::Summary,
            ..Default::default()
        };
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t1_id = t1.id.clone();
        coordinator.add_card(OvernightTaskCard::from_task(t1));
        coordinator.mark_completed(&t1_id, "a".repeat(300));
        let report = coordinator.aggregate_results();
        assert!(report.contains("..."));
    }

    #[test]
    fn test_aggregation_mode_errors_only() {
        let config = CoordinatorConfig {
            aggregation_mode: AggregationMode::ErrorsOnly,
            ..Default::default()
        };
        let mut coordinator = TaskCoordinator::new(config);
        let t1 = OvernightTask::new("任务1", "test", 5);
        let t1_id = t1.id.clone();
        coordinator.add_card(OvernightTaskCard::from_task(t1));
        coordinator.mark_failed(&t1_id, "错误信息".to_string());
        let report = coordinator.aggregate_results();
        assert!(report.contains("失败任务"));
        assert!(report.contains("错误信息"));
    }
}
