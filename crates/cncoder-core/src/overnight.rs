// =============================================================================
// CnCoder Core - Overnight 后台持续运行模式
// =============================================================================
// 借鉴 jcode `jcode-overnight-core`：
// - 后台持续运行 Agent，处理任务队列
// - 支持任务优先级和调度
// - 支持会话持久化和恢复
// - 支持空闲时自动休眠和唤醒
// - 内存管理：定期清理和压缩
//
// Overnight 模式的核心价值：
//   用户在夜间/离开时让 CnCoder 持续处理积压任务，
//   如代码审查、测试生成、文档编写、重构等。
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tokio::task::JoinHandle;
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
pub struct OvernightManager {
    /// 配置
    config: OvernightConfig,
    /// 待执行任务队列（按优先级排序）
    pending_tasks: BinaryHeap<PriorityTask>,
    /// 运行中任务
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
            config,
            pending_tasks: BinaryHeap::new(),
            running_tasks: HashMap::new(),
            completed_tasks: Vec::new(),
            state: OvernightState::Idle,
            state_changed_at: Instant::now(),
            started_at: None,
            cancel_token: None,
            total_submitted: 0,
            total_completed: 0,
            total_failed: 0,
            executor: None,
        }
    }

    /// 设置任务执行器
    pub fn set_executor(&mut self, executor: Arc<dyn OvernightTaskExecutor>) {
        self.executor = Some(executor);
    }

    // ── 生命周期管理 ──

    /// 启动 Overnight 模式
    ///
    /// 在后台 tokio 任务中启动任务调度循环。
    pub fn start(&mut self) -> CoreResult<()> {
        if self.state == OvernightState::Running {
            return Err(CoreError::SessionError(
                "Overnight 模式已在运行中".to_string(),
            ));
        }

        let cancel_token = CancellationToken::new();
        let child_token = cancel_token.clone();
        self.cancel_token = Some(cancel_token);

        self.transition_to(OvernightState::Running);
        self.started_at = Some(Instant::now());

        let config = self.config.clone();
        let executor = self
            .executor
            .clone()
            .ok_or_else(|| CoreError::SessionError("未设置任务执行器".to_string()))?;

        info!("Overnight 模式已启动: max_concurrent={}", config.max_concurrent_tasks);

        // 在后台 task 中运行调度循环
        let dispatch_handle = tokio::spawn(async move {
            run_dispatch_loop(config, executor, child_token).await;
        });

        // 用特殊前缀标记调度循环的 handle
        self.running_tasks
            .insert("__overnight_dispatch_loop__".to_string(), dispatch_handle);

        Ok(())
    }

    /// 停止 Overnight 模式
    pub fn stop(&mut self) -> CoreResult<()> {
        if self.state != OvernightState::Running
            && self.state != OvernightState::Paused
            && self.state != OvernightState::Sleeping
        {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下停止",
                self.state
            )));
        }

        info!("正在停止 Overnight 模式...");

        // 发送取消信号
        if let Some(token) = self.cancel_token.take() {
            token.cancel();
        }

        // 移除调度循环 handle
        self.running_tasks.remove("__overnight_dispatch_loop__");

        // 将所有运行中的任务中止
        for (task_id, handle) in self.running_tasks.drain() {
            debug!("中止运行中任务: {}", task_id);
            handle.abort();
        }

        self.transition_to(OvernightState::Stopped);
        self.started_at = None;

        info!("Overnight 模式已停止");
        Ok(())
    }

    /// 暂停
    pub fn pause(&mut self) -> CoreResult<()> {
        if self.state != OvernightState::Running {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下暂停",
                self.state
            )));
        }
        self.transition_to(OvernightState::Paused);
        info!("Overnight 模式已暂停");
        Ok(())
    }

    /// 恢复
    pub fn resume(&mut self) -> CoreResult<()> {
        if self.state != OvernightState::Paused && self.state != OvernightState::Sleeping {
            return Err(CoreError::SessionError(format!(
                "无法在 {} 状态下恢复",
                self.state
            )));
        }
        self.transition_to(OvernightState::Running);
        info!("Overnight 模式已恢复");
        Ok(())
    }

    // ── 任务管理 ──

    /// 提交任务
    ///
    /// # 返回
    /// 任务 ID
    pub fn submit_task(&mut self, task: OvernightTask) -> CoreResult<String> {
        if self.pending_tasks.len() >= self.config.max_queue_size {
            return Err(CoreError::SessionError(format!(
                "任务队列已满（容量: {}）",
                self.config.max_queue_size
            )));
        }

        let task_id = task.id.clone();
        info!(
            "任务已提交: id={}, name={}, priority={}",
            task_id, task.name, task.priority
        );

        self.pending_tasks.push(PriorityTask::new(task));
        self.total_submitted += 1;

        // 如果处于休眠状态，唤醒
        if self.state == OvernightState::Sleeping {
            self.transition_to(OvernightState::Running);
        }

        Ok(task_id)
    }

    /// 取消任务
    pub fn cancel_task(&mut self, task_id: &str) -> CoreResult<()> {
        // 检查运行中的任务
        if let Some(handle) = self.running_tasks.remove(task_id) {
            handle.abort();
            info!("已取消运行中任务: {}", task_id);
            self.record_task_cancelled(task_id);
            return Ok(());
        }

        // 检查待执行队列中的任务
        // BinaryHeap 不支持按 id 移除，需要重建
        let old_queue = std::mem::replace(&mut self.pending_tasks, BinaryHeap::new());
        let mut found = false;
        for pt in old_queue {
            if pt.task.id == task_id {
                info!("已取消待执行任务: {}", task_id);
                found = true;
            } else {
                self.pending_tasks.push(pt);
            }
        }

        if found {
            Ok(())
        } else {
            Err(CoreError::SessionError(format!(
                "未找到任务: {}",
                task_id
            )))
        }
    }

    /// 获取任务状态
    pub fn get_task_status(&self, task_id: &str) -> Option<OvernightTaskStatus> {
        if self.running_tasks.contains_key(task_id) {
            return Some(OvernightTaskStatus::Running);
        }

        for pt in &self.pending_tasks {
            if pt.task.id == task_id {
                return Some(pt.task.status);
            }
        }

        for task in &self.completed_tasks {
            if task.id == task_id {
                return Some(task.status);
            }
        }

        None
    }

    /// 列出所有任务
    pub fn list_tasks(&self) -> Vec<&OvernightTask> {
        let mut tasks: Vec<&OvernightTask> = Vec::new();

        for pt in &self.pending_tasks {
            tasks.push(&pt.task);
        }

        for task in &self.completed_tasks {
            tasks.push(task);
        }

        tasks
    }

    /// 获取当前状态
    pub fn get_state(&self) -> OvernightState {
        self.state
    }

    /// 获取统计信息
    pub fn get_stats(&self) -> OvernightStats {
        let uptime_secs = self
            .started_at
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);

        OvernightStats {
            total_submitted: self.total_submitted,
            total_completed: self.total_completed,
            total_failed: self.total_failed,
            currently_running: self.running_tasks.len().saturating_sub(
                if self.running_tasks.contains_key("__overnight_dispatch_loop__") {
                    1
                } else {
                    0
                },
            ),
            queue_size: self.pending_tasks.len(),
            uptime_secs,
            state: self.state.to_string(),
        }
    }

    // ── 内部方法 ──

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
    fn record_task_result(
        &mut self,
        task_id: &str,
        status: OvernightTaskStatus,
        result: Option<String>,
        error: Option<String>,
    ) {
        let now = Utc::now().to_rfc3339();
        let completed_task = OvernightTask {
            id: task_id.to_string(),
            name: String::new(),
            prompt: String::new(),
            priority: 0,
            status,
            created_at: now.clone(),
            started_at: None,
            completed_at: Some(now),
            result,
            error,
            working_dir: None,
            session_id: None,
            tags: Vec::new(),
        };
        self.completed_tasks.push(completed_task);

        const MAX_COMPLETED: usize = 1000;
        if self.completed_tasks.len() > MAX_COMPLETED {
            let excess = self.completed_tasks.len() - MAX_COMPLETED;
            self.completed_tasks.drain(0..excess);
        }

        self.persist_task_result(task_id);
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

        let file_path = std::path::PathBuf::from(&results_dir)
            .join(format!("overnight_task_{}.json", task_id));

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
async fn run_dispatch_loop(
    config: OvernightConfig,
    executor: Arc<dyn OvernightTaskExecutor>,
    cancel_token: CancellationToken,
) {
    info!("Overnight 调度循环已启动");

    let mut tick_interval = tokio::time::interval(Duration::from_secs(1));
    tick_interval.tick().await;

    let mut last_activity = Instant::now();
    let mut active_handles: HashMap<String, JoinHandle<()>> = HashMap::new();

    loop {
        tokio::select! {
            _ = cancel_token.cancelled() => {
                info!("收到取消信号，调度循环退出");
                for (id, handle) in active_handles.drain() {
                    debug!("取消活跃任务: {}", id);
                    handle.abort();
                }
                return;
            }
            _ = tick_interval.tick() => {
                let manager = global_overnight_manager();
                let mut mgr = manager.lock().unwrap_or_else(|e| e.into_inner());

                active_handles.retain(|id, handle| {
                    if handle.is_finished() {
                        debug!("任务已完成: {}", id);
                        mgr.running_tasks.remove(id);
                        false
                    } else {
                        true
                    }
                });

                let max_concurrent = config.max_concurrent_tasks;
                let available_slots = max_concurrent.saturating_sub(active_handles.len());

                if available_slots > 0 {
                    for _ in 0..available_slots {
                        let task = mgr.pending_tasks.pop();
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
                                let task_clone = pt.task.clone();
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

                                    let mgr = global_overnight_manager();
                                    let mut mgr = mgr.lock().unwrap_or_else(|e| e.into_inner());

                                    match task_result {
                                        Ok(output) => {
                                            info!("任务完成: {}", finished_task_id);
                                            mgr.total_completed += 1;
                                            mgr.record_task_result(
                                                &finished_task_id,
                                                OvernightTaskStatus::Completed,
                                                Some(output),
                                                None,
                                            );
                                        }
                                        Err(err) => {
                                            warn!("任务失败: {} - {}", finished_task_id, err);
                                            mgr.total_failed += 1;
                                            mgr.record_task_result(
                                                &finished_task_id,
                                                OvernightTaskStatus::Failed,
                                                None,
                                                Some(err),
                                            );
                                        }
                                    }
                                });

                                active_handles.insert(task_id_for_handle, handle);
                                last_activity = Instant::now();
                            }
                            None => break,
                        }
                    }
                }

                let is_idle = active_handles.is_empty() && mgr.pending_tasks.is_empty();
                if is_idle {
                    let idle_duration = last_activity.elapsed().as_secs();
                    if idle_duration >= config.idle_timeout_secs
                        && mgr.state == OvernightState::Running
                    {
                        mgr.transition_to(OvernightState::Sleeping);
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
    OVERNIGHT_MANAGER.get_or_init(|| {
        Mutex::new(OvernightManager::new(OvernightConfig::default()))
    })
}

/// 初始化全局 Overnight 管理器
///
/// 在使用前调用，设置自定义配置。
pub fn init_overnight_manager(config: OvernightConfig) {
    let executor_set = config.enabled;
    OVERNIGHT_MANAGER.get_or_init(|| {
        Mutex::new(OvernightManager::new(config))
    });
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

    #[test]
    fn test_global_manager() {
        let mgr = global_overnight_manager();
        let state = mgr.lock().unwrap_or_else(|e| e.into_inner()).get_state();
        assert_eq!(state, OvernightState::Idle);
    }
}

