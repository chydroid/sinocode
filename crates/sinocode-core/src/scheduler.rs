// =============================================================================
// SinoCode Core - 定时任务调度器
// =============================================================================
// 支持两种调度模式：
// 1. Cron 表达式定时执行任务（如工作日9点自动审查）
// 2. 固定间隔循环执行任务（如每5分钟循环审查）
//
// 本模块只做到期判定与状态推进（`TaskScheduler::tick` / `next_due_at`），执行由
// 宿主负责：目前的消费者是 `sinocode-cli` 的 REPL 泵（`repl/pump.rs`，到点把任务
// 载荷按命令或提示词在本会话执行）。任务只活在进程内，不落盘、不跨会话补跑。
// =============================================================================

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// 宿主与 AgentLoop 共享的调度器句柄。
///
/// REPL 的空闲泵负责到期执行，AgentLoop 的 `schedule_*` 工具负责登记/管理；
/// 两者必须指向**同一个** TaskScheduler，否则模型登记的任务永远不会触发。
pub type SharedTaskScheduler = Arc<std::sync::Mutex<TaskScheduler>>;

/// 定时任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledTask {
    /// 任务 ID
    pub id: String,
    /// 任务名称
    pub name: String,
    /// 调度模式
    pub schedule: ScheduleMode,
    /// 要执行的命令
    pub command: String,
    /// 命令参数
    pub args: Option<String>,
    /// 是否启用
    pub enabled: bool,
    /// 上次执行时间
    pub last_run: Option<String>,
    /// 下次执行时间
    pub next_run: Option<String>,
    /// 执行次数
    pub run_count: u32,
    /// 创建时间
    pub created_at: String,
}

/// 调度模式
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleMode {
    /// Cron 表达式
    Cron {
        /// cron 表达式（简化版：分 时 日 月 周）
        expression: String,
    },
    /// 固定间隔
    Interval {
        /// 间隔秒数
        seconds: u64,
        /// 间隔描述（如 "5m", "1h"）
        description: String,
    },
    /// 一次性延迟
    Once {
        /// 延迟秒数
        delay_seconds: u64,
    },
}

/// 调度器事件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SchedulerEvent {
    /// 任务触发
    TaskTriggered { task_id: String, command: String },
    /// 任务完成
    TaskCompleted { task_id: String, success: bool },
    /// 任务错误
    TaskError { task_id: String, error: String },
}

// =============================================================================
// 简化版 Cron 解析器
// =============================================================================

/// 简化版 Cron 解析器
/// 支持格式：分 时 日 月 周
/// 例如："0 9 * * 1-5" = 工作日9点
///        "*/5 * * * *" = 每5分钟
pub fn parse_cron(expression: &str) -> Result<CronSchedule, String> {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(format!("Cron 表达式需要5个字段，当前有{}个", parts.len()));
    }

    Ok(CronSchedule {
        minute: parse_cron_field(parts[0], 0, 59)?,
        hour: parse_cron_field(parts[1], 0, 23)?,
        day_of_month: parse_cron_field(parts[2], 1, 31)?,
        month: parse_cron_field(parts[3], 1, 12)?,
        day_of_week: parse_cron_field(parts[4], 0, 6)?,
    })
}

/// Cron 调度表
#[derive(Debug, Clone)]
pub struct CronSchedule {
    minute: CronField,
    hour: CronField,
    day_of_month: CronField,
    month: CronField,
    day_of_week: CronField,
}

/// Cron 字段
#[derive(Debug, Clone)]
struct CronField {
    values: Vec<u32>,
}

/// 解析单个 Cron 字段
fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<CronField, String> {
    let mut values = Vec::new();
    // 校验值是否落在 [min, max] 区间内
    let check_range = |v: u32| -> Result<(), String> {
        if v < min || v > max {
            return Err(format!("值 {} 超出范围 [{}, {}]", v, min, max));
        }
        Ok(())
    };

    if field == "*" {
        for v in min..=max {
            values.push(v);
        }
    } else if field.contains('/') {
        let parts: Vec<&str> = field.split('/').collect();
        if parts.len() != 2 {
            return Err("无效的步长表达式".to_string());
        }
        let step: u32 = parts[1].parse().map_err(|_| "无效的步长".to_string())?;
        if step == 0 {
            return Err("步长不能为 0".to_string());
        }
        let start = if parts[0] == "*" {
            min
        } else {
            let s: u32 = parts[0].parse().map_err(|_| "无效的起始值".to_string())?;
            check_range(s)?;
            s
        };
        let mut v = start;
        while v <= max {
            values.push(v);
            v = match v.checked_add(step) {
                Some(n) => n,
                None => break,
            };
        }
    } else if field.contains('-') {
        let parts: Vec<&str> = field.split('-').collect();
        if parts.len() != 2 {
            return Err("无效的范围表达式".to_string());
        }
        let start: u32 = parts[0].parse().map_err(|_| "无效的范围起始".to_string())?;
        let end: u32 = parts[1].parse().map_err(|_| "无效的范围结束".to_string())?;
        check_range(start)?;
        check_range(end)?;
        if start > end {
            return Err(format!("范围起始 {} 大于结束 {}", start, end));
        }
        for v in start..=end {
            values.push(v);
        }
    } else if field.contains(',') {
        for part in field.split(',') {
            let v: u32 = part.parse().map_err(|_| "无效的值".to_string())?;
            check_range(v)?;
            values.push(v);
        }
    } else {
        let v: u32 = field.parse().map_err(|_| "无效的值".to_string())?;
        check_range(v)?;
        values.push(v);
    }

    Ok(CronField { values })
}

impl CronSchedule {
    /// 检查给定时间是否匹配
    ///
    /// **BUG-040 修复**：原实现接受 `DateTime<Utc>` 但用户配置 cron 表达式时
    /// 语义上期望本地时间（如 `"0 9 * * 1-5"` 表示工作日 9 点，指本地 9 点）。
    /// 使用 UTC 会导致东八区用户在 UTC 9 点（本地 17 点）触发。
    /// 现改为接受 `DateTime<Local>`，调用方需传入本地时间。
    pub fn matches(&self, time: &DateTime<chrono::Local>) -> bool {
        self.minute.values.contains(&time.minute())
            && self.hour.values.contains(&time.hour())
            && self.day_of_month.values.contains(&time.day())
            && self.month.values.contains(&time.month())
            && self
                .day_of_week
                .values
                .contains(&time.weekday().num_days_from_monday())
    }

    /// 计算下次执行时间（简化实现）
    ///
    /// **BUG-040 修复**：返回 `Option`，无匹配时返回 None（原实现返回 from+7天，
    /// 调用方无法区分"7天后执行"和"7天内无匹配"）。
    pub fn next_run_after(
        &self,
        from: &DateTime<chrono::Local>,
    ) -> Option<DateTime<chrono::Local>> {
        let mut check = *from;
        // 逐分钟检查。原实现固定只搜索 7 天，这会导致低频 cron 任务（如
        // "0 0 1 * *" 每月的 1 号、"0 30 15 * *" 某一天）在本次触发后若下次
        // 触发时间落在 7 天之外，next_run 返回 None，`check_due_tasks` 因而
        // 不再判定任务到期，任务从此永久失效（状态泄漏，永不触发）。
        // R13-SCHED-1 修复：把搜索窗口扩到跨一整年（366 天），覆盖任意
        // "某月某日"类低频调度，保证低频 cron 任务仍能周期触发。
        const MAX_SEARCH_MINS: u32 = 366 * 24 * 60;
        for _ in 0..MAX_SEARCH_MINS {
            check += chrono::Duration::minutes(1);
            if self.matches(&check) {
                return Some(check);
            }
        }
        None
    }

    /// 兼容旧 API：接受 UTC 时间并在内部转换为本地时间。
    /// **已废弃**：新代码应直接使用 `matches` / `next_run_after` 的本地时间版本。
    #[deprecated(note = "使用接受 DateTime<Local> 的 matches 代替")]
    pub fn matches_utc(&self, time: &DateTime<Utc>) -> bool {
        self.matches(&time.with_timezone(&chrono::Local))
    }
}

// =============================================================================
// 时间间隔解析
// =============================================================================

/// 解析时间间隔字符串
/// 支持：5s, 5m, 1h, 1d
pub fn parse_interval(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("间隔不能为空".to_string());
    }

    let (num_part, unit) = if let Some(s) = s.strip_suffix('s') {
        (s, "s")
    } else if let Some(s) = s.strip_suffix('m') {
        (s, "m")
    } else if let Some(s) = s.strip_suffix('h') {
        (s, "h")
    } else if let Some(s) = s.strip_suffix('d') {
        (s, "d")
    } else {
        return Err("间隔单位必须是 s/m/h/d".to_string());
    };

    let num: u64 = num_part.parse().map_err(|_| "无效的数字".to_string())?;

    // 使用 checked_mul 防止大数乘法溢出（release 构建下回绕会导致调度时间错误）
    let secs = match unit {
        "s" => num,
        "m" => num
            .checked_mul(60)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "h" => num
            .checked_mul(3600)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "d" => num
            .checked_mul(86400)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        // P7.3f: unreachable! 改为返回错误，避免未来扩展 unit 时 panic
        _ => return Err(format!("未知的间隔单位: {}（仅支持 s/m/h/d）", unit)),
    };
    // 0 秒间隔在宿主里是永不满足的到期条件（next_run 恒等于触发时刻），
    // REPL 泵按「最早到期」武装定时器时会把空闲唤醒变成紧循环。
    if secs == 0 {
        return Err("间隔至少 1 秒".to_string());
    }
    Ok(Duration::from_secs(secs))
}

// =============================================================================
// 任务调度器
// =============================================================================

/// 任务调度器
///
/// 管理定时任务的注册、删除、启用/禁用等操作。
/// 到期推进由宿主调用 `tick`，本模块自己不含运行循环。
pub struct TaskScheduler {
    /// 已注册的任务
    tasks: Vec<ScheduledTask>,
    /// 自增计数器，用于生成唯一任务 ID（不随删除回退）
    next_task_seq: u64,
}

impl TaskScheduler {
    /// 创建新的任务调度器
    pub fn new() -> Self {
        Self {
            tasks: Vec::new(),
            next_task_seq: 0,
        }
    }

    /// 添加 cron 任务
    pub fn add_cron_task(
        &mut self,
        name: String,
        expression: &str,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        let schedule = parse_cron(expression)?;
        self.next_task_seq += 1;
        let id = format!("cron_{}", self.next_task_seq);
        let now = chrono::Local::now();
        // BUG-040 修复：使用本地时间匹配 cron 表达式
        let next_run = schedule.next_run_after(&now);

        self.tasks.push(ScheduledTask {
            id: id.clone(),
            name,
            schedule: ScheduleMode::Cron {
                expression: expression.to_string(),
            },
            command,
            args,
            enabled: true,
            last_run: None,
            next_run: next_run.map(|t| t.to_rfc3339()),
            run_count: 0,
            created_at: now.to_rfc3339(),
        });

        Ok(id)
    }

    /// 添加间隔任务
    pub fn add_interval_task(
        &mut self,
        name: String,
        interval: &str,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        let duration = parse_interval(interval)?;
        self.next_task_seq += 1;
        let id = format!("interval_{}", self.next_task_seq);
        let now = Utc::now();
        let next_run =
            now + chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::seconds(300));

        self.tasks.push(ScheduledTask {
            id: id.clone(),
            name,
            schedule: ScheduleMode::Interval {
                seconds: duration.as_secs(),
                description: interval.to_string(),
            },
            command,
            args,
            enabled: true,
            last_run: None,
            next_run: Some(next_run.to_rfc3339()),
            run_count: 0,
            created_at: now.to_rfc3339(),
        });

        Ok(id)
    }

    /// 添加一次性延迟任务（对标 DSH `schedule_create` 的 delay 形态）。
    pub fn add_once_task(
        &mut self,
        name: String,
        delay_seconds: u64,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        if delay_seconds == 0 {
            return Err("delay_seconds 必须大于 0".to_string());
        }
        self.next_task_seq += 1;
        let id = format!("once_{}", self.next_task_seq);
        let now = Utc::now();
        let next_run = now + chrono::Duration::seconds(delay_seconds as i64);
        self.tasks.push(ScheduledTask {
            id: id.clone(),
            name,
            schedule: ScheduleMode::Once { delay_seconds },
            command,
            args,
            enabled: true,
            last_run: None,
            next_run: Some(next_run.to_rfc3339()),
            run_count: 0,
            created_at: now.to_rfc3339(),
        });
        Ok(id)
    }

    /// 列出所有任务
    pub fn list_tasks(&self) -> &[ScheduledTask] {
        &self.tasks
    }

    /// 就地更新任务的可改字段；返回是否命中。
    ///
    /// 只开放 `name` / `command` / `enabled`：调度表达式一旦创建就不可变，
    /// 改表达式等价于"取消旧任务 + 新建"，避免出现同一个 id 语义漂移。
    pub fn update_task(
        &mut self,
        id: &str,
        name: Option<String>,
        command: Option<String>,
        enabled: Option<bool>,
    ) -> bool {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        if let Some(name) = name {
            task.name = name;
        }
        if let Some(command) = command {
            task.command = command;
        }
        if let Some(enabled) = enabled {
            task.enabled = enabled;
        }
        true
    }

    /// 删除任务
    pub fn remove_task(&mut self, task_id: &str) -> bool {
        let len_before = self.tasks.len();
        self.tasks.retain(|t| t.id != task_id);
        self.tasks.len() != len_before
    }

    /// 启用/禁用任务
    pub fn toggle_task(&mut self, task_id: &str) -> bool {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
            task.enabled = !task.enabled;
            task.enabled
        } else {
            false
        }
    }

    /// 推进所有到期任务并返回触发事件。
    ///
    /// 这是唯一的到期判定：REPL 的空闲泵和 `SchedulerRunner` 后台循环都走这里。
    /// 两处各写一份的话，任一侧改了重排策略，另一侧就会静默漂移（补射/漏射不一致）。
    ///
    /// 触发的同时把 `next_run` 推到下一个周期，因此进程空闲很久后只会补射一次，
    /// 不会把欠下的 N 个周期一次性打满。
    pub fn tick(&mut self, now: DateTime<Utc>) -> Vec<SchedulerEvent> {
        let mut events = Vec::new();
        for task in self.tasks.iter_mut() {
            if !task.enabled || !is_due(task.next_run.as_ref(), &now) {
                continue;
            }
            events.push(SchedulerEvent::TaskTriggered {
                task_id: task.id.clone(),
                command: task.command.clone(),
            });
            task.last_run = Some(now.to_rfc3339());
            task.run_count += 1;
            task.next_run = Self::compute_next_run(&task.schedule, &now);
        }
        events
    }

    /// 最早的下一个到期时刻（只看到启用的任务）。
    ///
    /// 调用方据此武装单个定时器，而不是按固定间隔空转轮询。
    pub fn next_due_at(&self) -> Option<DateTime<Utc>> {
        self.tasks
            .iter()
            .filter(|task| task.enabled)
            .filter_map(|task| parse_rfc3339(task.next_run.as_ref()))
            .min()
    }

    /// 根据调度模式计算下次执行时间
    fn compute_next_run(schedule: &ScheduleMode, now: &DateTime<Utc>) -> Option<String> {
        match schedule {
            ScheduleMode::Cron { expression } => {
                // BUG-040 修复：cron 表达式语义为本地时间，需转换
                let local_now = now.with_timezone(&chrono::Local);
                parse_cron(expression)
                    .ok()
                    .and_then(|s| s.next_run_after(&local_now).map(|t| t.to_rfc3339()))
            }
            ScheduleMode::Interval { seconds, .. } => {
                let next = *now
                    + chrono::Duration::from_std(std::time::Duration::from_secs(*seconds))
                        .unwrap_or(chrono::Duration::seconds(300));
                Some(next.to_rfc3339())
            }
            ScheduleMode::Once { .. } => {
                // 一次性任务不设置下次执行时间
                None
            }
        }
    }
}

/// 解析 `next_run` 的 RFC3339 时间戳；格式错误时按「未到期」处理。
fn parse_rfc3339(value: Option<&String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn is_due(next_run: Option<&String>, now: &DateTime<Utc>) -> bool {
    parse_rfc3339(next_run).is_some_and(|t| t <= *now)
}

impl Default for TaskScheduler {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 调度器后台运行器
// =============================================================================

/// 调度器后台运行器
///
/// 包装 `TaskScheduler` 在独立的后台 tokio 任务中运行，使其不依赖 CLI 会话
/// 保持运行。
///
/// REPL 不用它：任务载荷是一条斜杠命令，必须与会话的其它轮次串行执行，不能从
/// 后台回调里插队，所以 REPL 走 `next_due_at` + 提示符排程（见 `repl/pump.rs`）。
/// 有事件循环、且命令执行能回到同一个任务里排队宿主（TUI/GUI）才适合用它。
///
/// 独立后台任务调度器：
///   - 后台 task 使用 `tokio::time::interval` 定时 tick
///   - 每次 tick 检查到期任务并触发回调
///   - 通过 `stop()` 优雅关闭
///
/// # 用法
/// ```ignore
/// let scheduler = Arc::new(Mutex::new(TaskScheduler::new()));
/// let runner = SchedulerRunner::new(scheduler.clone());
/// let handle = runner.start(move |event| {
///     println!("调度事件: {:?}", event);
/// }).await;
/// // ... 后台运行中 ...
/// handle.stop().await; // 优雅停止
/// ```
pub struct SchedulerRunner {
    scheduler: Arc<std::sync::Mutex<TaskScheduler>>,
}

/// 调度器后台运行句柄
///
/// 通过 `stop()` 方法优雅停止后台调度循环。
pub struct SchedulerHandle {
    stop_tx: tokio::sync::oneshot::Sender<()>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl SchedulerHandle {
    /// 停止后台调度循环并等待后台任务退出
    pub async fn stop(mut self) {
        // Bug L3 修复：stop 信号丢失会导致后台调度循环无法退出
        // oneshot::Sender::send 是同步方法（非 async），不需要 await
        if self.stop_tx.send(()).is_err() {
            tracing::warn!("发送 stop 信号失败（scheduler 可能已退出）");
        }
        if let Some(handle) = self.join_handle.take() {
            if let Err(e) = handle.await {
                tracing::warn!("等待 scheduler 后台任务退出失败: {}", e);
            }
        }
    }
}

/// 默认 tick 间隔（秒）
const DEFAULT_TICK_INTERVAL_SECS: u64 = 30;

impl SchedulerRunner {
    /// 创建调度器后台运行器
    pub fn new(scheduler: Arc<std::sync::Mutex<TaskScheduler>>) -> Self {
        Self { scheduler }
    }

    /// 启动后台调度循环
    ///
    /// # 参数
    /// - `callback`: 任务触发时的回调函数，接收 `SchedulerEvent`
    ///
    /// # 返回
    /// `SchedulerHandle`，可通过 `stop()` 停止
    pub async fn start<F>(&self, callback: F) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        self.start_with_interval(callback, DEFAULT_TICK_INTERVAL_SECS)
            .await
    }

    /// 启动后台调度循环（自定义 tick 间隔）
    ///
    /// # 参数
    /// - `callback`: 任务触发时的回调函数
    /// - `tick_interval_secs`: tick 间隔（秒），最小 1 秒
    pub async fn start_with_interval<F>(
        &self,
        callback: F,
        tick_interval_secs: u64,
    ) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        let tick_secs = tick_interval_secs.max(1);
        let scheduler = self.scheduler.clone();
        let callback = Arc::new(callback);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        let join_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(tick_secs));
            // 第一个 tick 立即触发，跳过（避免启动时立即检查）
            interval.tick().await;

            // pin stop_rx 使其可在 select! 循环中多次轮询
            tokio::pin!(stop_rx);

            loop {
                // 等待下一个 tick 或停止信号
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = &mut stop_rx => {
                        tracing::info!("调度器后台循环已停止");
                        return;
                    }
                }

                // 检查到期任务
                let events = Self::check_due_tasks(&scheduler);
                for event in events {
                    callback(event);
                }
            }
        });

        SchedulerHandle {
            stop_tx,
            join_handle: Some(join_handle),
        }
    }

    /// 检查到期任务并更新状态（到期判定见 [`TaskScheduler::tick`]）
    fn check_due_tasks(scheduler: &Arc<std::sync::Mutex<TaskScheduler>>) -> Vec<SchedulerEvent> {
        let mut scheduler = scheduler.lock().unwrap_or_else(|e| e.into_inner());
        scheduler.tick(Utc::now())
    }
}

impl TaskScheduler {
    /// 获取所有任务的可变引用（宿主侧需要直接改写字段时用；常规推进走 `tick`）
    pub fn list_tasks_mut(&mut self) -> &mut Vec<ScheduledTask> {
        &mut self.tasks
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cron_every_minute() {
        let schedule = parse_cron("* * * * *").unwrap();
        let now = chrono::Local::now();
        assert!(schedule.matches(&now));
    }

    #[test]
    fn test_parse_cron_specific_time() {
        let schedule = parse_cron("0 9 * * 1-5").unwrap();
        // 验证解析成功
        assert!(schedule.hour.values.contains(&9));
        // "1-5" 表示周一到周五，值为 [1, 2, 3, 4, 5]
        assert!(schedule.day_of_week.values.contains(&1));
        assert!(schedule.day_of_week.values.contains(&5));
    }

    #[test]
    fn test_parse_cron_invalid() {
        assert!(parse_cron("invalid").is_err());
        assert!(parse_cron("1 2 3").is_err());
    }

    #[test]
    fn test_parse_interval() {
        assert_eq!(parse_interval("5s").unwrap(), Duration::from_secs(5));
        assert_eq!(parse_interval("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_interval("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_interval("1d").unwrap(), Duration::from_secs(86400));
    }

    #[test]
    fn test_parse_interval_invalid() {
        assert!(parse_interval("").is_err());
        assert!(parse_interval("5x").is_err());
        // 0 秒会让宿主永远处于「已到期」，空闲唤醒变成紧循环
        assert!(parse_interval("0s").is_err());
        assert!(parse_interval("0m").is_err());
    }

    #[test]
    fn test_scheduler_add_cron_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler.add_cron_task(
            "每日审查".to_string(),
            "0 9 * * *",
            "/review".to_string(),
            None,
        );
        assert!(id.is_ok());
        assert_eq!(scheduler.list_tasks().len(), 1);
    }

    #[test]
    fn test_scheduler_add_interval_task() {
        let mut scheduler = TaskScheduler::new();
        let id =
            scheduler.add_interval_task("循环审查".to_string(), "5m", "/review".to_string(), None);
        assert!(id.is_ok());
        assert_eq!(scheduler.list_tasks().len(), 1);
    }

    #[test]
    fn test_scheduler_remove_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "1m", "/review".to_string(), None)
            .unwrap();
        assert!(scheduler.remove_task(&id));
        assert_eq!(scheduler.list_tasks().len(), 0);
    }

    #[test]
    fn test_scheduler_toggle_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "1m", "/review".to_string(), None)
            .unwrap();
        // 初始 enabled=true，toggle 后变为 false
        assert!(!scheduler.toggle_task(&id));
    }

    #[test]
    fn test_cron_next_run() {
        let schedule = parse_cron("0 9 * * *").unwrap();
        let now = chrono::Local::now();
        let next = schedule
            .next_run_after(&now)
            .expect("应在 7 天内找到下次执行时间");
        assert!(next > now);
        assert_eq!(next.hour(), 9);
        assert_eq!(next.minute(), 0);
    }

    // ── SchedulerRunner 测试 ──

    #[test]
    fn test_check_due_tasks_finds_overdue_task() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();

        // 手动将 next_run 设为过去时间，使其立即到期
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SchedulerEvent::TaskTriggered { task_id, command } => {
                assert!(task_id.starts_with("interval_"));
                assert_eq!(command, "/review");
            }
            _ => panic!("期望 TaskTriggered 事件"),
        }

        // 验证任务状态已更新
        let scheduler = scheduler_arc.lock().unwrap_or_else(|e| e.into_inner());
        let task = &scheduler.list_tasks()[0];
        assert_eq!(task.run_count, 1);
        assert!(task.last_run.is_some());
        // next_run 应已更新为未来时间
        let next_run = task.next_run.as_ref().unwrap();
        let next = DateTime::parse_from_rfc3339(next_run)
            .unwrap()
            .with_timezone(&Utc);
        assert!(next > Utc::now());
    }

    #[test]
    fn test_check_due_tasks_skips_disabled() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        scheduler.toggle_task(&id); // 禁用

        // 设为过去时间
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);
        assert!(events.is_empty());
    }

    #[test]
    fn test_check_due_tasks_skips_future_tasks() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("未来任务".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        // next_run 默认是未来时间，不会触发

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);
        assert!(events.is_empty());
    }

    // ── TaskScheduler::tick / next_due_at（REPL 空闲泵的驱动入口）──

    #[test]
    fn test_tick_fires_once_and_reschedules() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[0].next_run =
            Some((Utc::now() - chrono::Duration::minutes(1)).to_rfc3339());

        let events = scheduler.tick(Utc::now());
        assert_eq!(events.len(), 1, "到期任务应触发一次");
        // 同一时刻再 tick 一次：next_run 已被推走，不得补射第二枪
        assert!(
            scheduler.tick(Utc::now()).is_empty(),
            "重复 tick 不应再次触发"
        );
        assert_eq!(scheduler.list_tasks()[0].run_count, 1);
    }

    #[test]
    fn test_tick_after_long_idle_does_not_catch_up_every_missed_period() {
        // 进程挂了三小时再回到提示符：只补一次，不是把欠下的 180 个周期一次性打满。
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("循环".to_string(), "1m", "/status".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[0].next_run =
            Some((Utc::now() - chrono::Duration::hours(3)).to_rfc3339());

        assert_eq!(scheduler.tick(Utc::now()).len(), 1, "长空闲只补射一次");
        let next = scheduler.list_tasks()[0]
            .next_run
            .as_ref()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
            .expect("间隔任务应已排下一次");
        assert!(next > Utc::now(), "下一次应落在未来: {next}");
    }

    #[test]
    fn test_next_due_at_skips_disabled_and_unparsable() {
        let mut scheduler = TaskScheduler::new();
        let disabled = scheduler
            .add_interval_task("禁用".to_string(), "1m", "/a".to_string(), None)
            .unwrap();
        scheduler.toggle_task(&disabled);
        scheduler
            .add_interval_task("坏时间戳".to_string(), "1m", "/b".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[1].next_run = Some("不是 RFC3339".to_string());
        assert_eq!(
            scheduler.next_due_at(),
            None,
            "禁用与不可解析都不该参与排程"
        );

        scheduler
            .add_interval_task("正常".to_string(), "1h", "/c".to_string(), None)
            .unwrap();
        let due = scheduler.next_due_at().expect("应排到正常任务");
        let expected = DateTime::parse_from_rfc3339(
            scheduler
                .list_tasks()
                .iter()
                .find(|t| t.command == "/c")
                .and_then(|t| t.next_run.as_ref())
                .expect("正常任务应已排程"),
        )
        .unwrap()
        .with_timezone(&Utc);
        assert_eq!(due, expected, "应取启用任务里最早的到期时刻");
    }

    #[test]
    fn test_compute_next_run_cron() {
        // BUG-040 修复后 cron 表达式语义为本地时间（如 "0 9 * * *" = 本地 9 点）。
        // 测试需用本地时区验证，而非 UTC。
        let schedule = ScheduleMode::Cron {
            expression: "0 9 * * *".to_string(),
        };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_some());
        let next_time = DateTime::parse_from_rfc3339(&next.unwrap())
            .unwrap()
            .with_timezone(&chrono::Local);
        assert_eq!(next_time.hour(), 9, "cron 0 9 * * * 应在本地 9 点触发");
        assert_eq!(next_time.minute(), 0);
        // 比较 local 时间确保 next 在未来
        let now_local = now.with_timezone(&chrono::Local);
        assert!(next_time > now_local);
    }

    #[test]
    fn test_compute_next_run_interval() {
        let schedule = ScheduleMode::Interval {
            seconds: 300,
            description: "5m".to_string(),
        };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_some());
        let next_time = DateTime::parse_from_rfc3339(&next.unwrap())
            .unwrap()
            .with_timezone(&Utc);
        // 5 分钟后
        let diff = next_time - now;
        assert!(diff.num_seconds() >= 299 && diff.num_seconds() <= 301);
    }

    #[test]
    fn test_compute_next_run_once() {
        let schedule = ScheduleMode::Once { delay_seconds: 60 };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_none()); // 一次性任务无下次执行
    }

    #[tokio::test]
    async fn test_scheduler_runner_start_and_stop() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "1m", "/test".to_string(), None)
            .unwrap();
        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));

        let runner = SchedulerRunner::new(scheduler_arc.clone());
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter_clone = counter.clone();

        // 启动后台循环（1 秒 tick）
        let handle = runner
            .start_with_interval(
                move |_event| {
                    counter_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
                1,
            )
            .await;

        // 等待 2.5 秒，应该至少触发 2 次 tick（但任务未到期，所以 counter 仍为 0）
        tokio::time::sleep(tokio::time::Duration::from_millis(2500)).await;
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "任务未到期，不应触发回调"
        );

        // 停止后台循环
        handle.stop().await;
    }

    #[tokio::test]
    async fn test_scheduler_runner_triggers_due_task() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("到期任务".to_string(), "1m", "/due".to_string(), None)
            .unwrap();

        // 设为过去时间使其立即到期
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let runner = SchedulerRunner::new(scheduler_arc.clone());

        let triggered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let triggered_clone = triggered.clone();

        let handle = runner
            .start_with_interval(
                move |event| {
                    if let SchedulerEvent::TaskTriggered { command, .. } = event {
                        triggered_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(command);
                    }
                },
                1,
            )
            .await;

        // 等待足够时间让 tick 触发（1 秒 tick + 处理时间）
        tokio::time::sleep(tokio::time::Duration::from_millis(1800)).await;

        handle.stop().await;

        let triggered = triggered.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!triggered.is_empty(), "应至少触发一次到期任务");
        assert_eq!(triggered[0], "/due");
    }
}
