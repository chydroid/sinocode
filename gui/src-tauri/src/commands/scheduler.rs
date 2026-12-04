// =============================================================================
// Tauri Commands - 定时任务管理（对标 DSH host-owned tasks）
// =============================================================================
//
// 用户级持久化任务表（~/.sinocode/scheduled_tasks.json，跨 GUI/TUI/REPL 共享）
// 的 GUI 管理面：列表 / 新建（cron / 间隔 / 一次性延迟）/ 改名改载荷 / 启停 /
// 删除。所有写操作经 `AppState.scheduler`（SharedTaskScheduler）走 core 的
// 变更方法（内部自动原子落盘），到点触发由宿主感知版常驻 watcher
// （`start_dynamic_hosted`，见 lib.rs setup）统一投递，前端只读展示。

use std::sync::Arc;

use serde::Serialize;

use crate::state::AppState;

/// 前端可见的任务视图（camelCase，字段与 core `ScheduledTask` 对齐）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskView {
    pub id: String,
    pub name: String,
    /// 调度模式序列化串（形如 `{"type":"cron","expression":"*/5 * * * *"}`）
    pub schedule: String,
    pub command: String,
    pub args: Option<String>,
    pub enabled: bool,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub run_count: u32,
    pub created_at: String,
    /// 到点是否在新会话执行（前端展示用）
    pub new_session: bool,
}

impl From<&sinocode_core::ScheduledTask> for ScheduledTaskView {
    fn from(task: &sinocode_core::ScheduledTask) -> Self {
        Self {
            id: task.id.clone(),
            name: task.name.clone(),
            schedule: serde_json::to_string(&task.schedule).unwrap_or_default(),
            command: task.command.clone(),
            args: task.args.clone(),
            enabled: task.enabled,
            last_run: task.last_run.clone(),
            next_run: task.next_run.clone(),
            run_count: task.run_count,
            created_at: task.created_at.clone(),
            new_session: task.new_session,
        }
    }
}

/// 列出全部定时任务（供前端「定时任务」面板展示 / 轮询刷新）。
#[tauri::command]
pub(crate) async fn list_scheduled_tasks(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ScheduledTaskView>, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    // 非触发宿主也保持内存表最新（只读刷新，不写盘）
    guard.refresh_from_storage();
    Ok(guard
        .list_tasks()
        .iter()
        .map(ScheduledTaskView::from)
        .collect())
}

/// 新建 cron 任务（表达式：分 时 日 月 周，简化版）。
#[tauri::command]
pub(crate) async fn create_cron_task(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    expression: String,
    command: String,
    args: Option<String>,
    new_session: Option<bool>,
) -> Result<String, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    guard.add_cron_task_ex(
        name,
        &expression,
        command,
        args,
        new_session.unwrap_or(false),
    )
}

/// 新建固定间隔任务（interval 形如 "30s" / "5m" / "1h" / "1d"）。
#[tauri::command]
pub(crate) async fn create_interval_task(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    interval: String,
    command: String,
    args: Option<String>,
    new_session: Option<bool>,
) -> Result<String, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    guard.add_interval_task_ex(name, &interval, command, args, new_session.unwrap_or(false))
}

/// 新建一次性延迟任务（delay_seconds 须 > 0；到点触发后不再重排）。
#[tauri::command]
pub(crate) async fn create_once_task(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    delay_seconds: u64,
    command: String,
    args: Option<String>,
    new_session: Option<bool>,
) -> Result<String, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    guard.add_once_task_ex(
        name,
        delay_seconds,
        command,
        args,
        new_session.unwrap_or(false),
    )
}

/// 更新任务的可改字段（name / command / enabled；调度表达式创建后不可变）。
/// 未传字段保持原值，返回是否命中。
#[tauri::command]
pub(crate) async fn update_scheduled_task(
    state: tauri::State<'_, Arc<AppState>>,
    task_id: String,
    name: Option<String>,
    command: Option<String>,
    enabled: Option<bool>,
) -> Result<bool, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    Ok(guard.update_task(&task_id, name, command, enabled))
}

/// 启用 / 禁用任务（toggle 语义）。
#[tauri::command]
pub(crate) async fn toggle_scheduled_task(
    state: tauri::State<'_, Arc<AppState>>,
    task_id: String,
) -> Result<bool, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    Ok(guard.toggle_task(&task_id))
}

/// 删除任务。
#[tauri::command]
pub(crate) async fn remove_scheduled_task(
    state: tauri::State<'_, Arc<AppState>>,
    task_id: String,
) -> Result<bool, String> {
    let mut guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    Ok(guard.remove_task(&task_id))
}

/// 调度器状态（面板顶栏提示用）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerStatusView {
    /// 本进程当前是否持有跨进程触发锁（true = 本进程负责触发任务）
    pub is_trigger_host: bool,
    /// 任务表是否已装配持久化（home 目录不可用为 false）
    pub has_storage: bool,
    /// 持久化路径（无则为 None）
    pub storage_path: Option<String>,
}

#[tauri::command]
pub(crate) async fn get_scheduler_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<SchedulerStatusView, String> {
    let guard = state
        .scheduler
        .lock()
        .map_err(|e| format!("调度器锁中毒: {e}"))?;
    // 探测性 acquire 会真的去创建 / 刷新触发锁文件，不能放进只读面板查询路径——
    // 这里只报告「表是否落盘 + 本进程是否持有触发锁（非破坏性探测）」。
    let is_trigger_host = sinocode_core::trigger_host_is_owner();
    Ok(SchedulerStatusView {
        is_trigger_host,
        has_storage: guard.has_storage(),
        storage_path: guard.storage_path_display(),
    })
}
