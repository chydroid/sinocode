// =============================================================================
// CnCoder Core - 定时任务调度器
// =============================================================================
// 支持两种调度模式：
// 1. Cron 表达式定时执行任务（如工作日9点自动审查）
// 2. 固定间隔循环执行任务（如每5分钟循环审查）
// =============================================================================

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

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
        return Err(format!(
            "Cron 表达式需要5个字段，当前有{}个",
            parts.len()
        ));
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
        let step: u32 = parts[1]
            .parse()
            .map_err(|_| "无效的步长".to_string())?;
        if step == 0 {
            return Err("步长不能为 0".to_string());
        }
        let start = if parts[0] == "*" {
            min
        } else {
            let s: u32 = parts[0]
                .parse()
                .map_err(|_| "无效的起始值".to_string())?;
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
        let start: u32 = parts[0]
            .parse()
            .map_err(|_| "无效的范围起始".to_string())?;
        let end: u32 = parts[1]
            .parse()
            .map_err(|_| "无效的范围结束".to_string())?;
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
    pub fn matches(&self, time: &DateTime<Utc>) -> bool {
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
    pub fn next_run_after(&self, from: &DateTime<Utc>) -> DateTime<Utc> {
        let mut check = *from;
        // 逐分钟检查（最多检查7天）
        for _ in 0..10080 {
            check += chrono::Duration::minutes(1);
            if self.matches(&check) {
                return check;
            }
        }
        check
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
        "m" => num.checked_mul(60).ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "h" => num.checked_mul(3600).ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "d" => num.checked_mul(86400).ok_or_else(|| "间隔过大（溢出）".to_string())?,
        _ => unreachable!(),
    };
    Ok(Duration::from_secs(secs))
}

// =============================================================================
// 任务调度器
// =============================================================================

/// 任务调度器
///
/// 管理定时任务的注册、删除、启用/禁用等操作。
/// 实际执行由 CLI 事件循环驱动，调度器本身不包含运行循环。
pub struct TaskScheduler {
    /// 已注册的任务
    tasks: Vec<ScheduledTask>,
    /// 自增计数器，用于生成唯一任务 ID（不随删除回退）
    next_task_seq: u64,
}

impl TaskScheduler {
    /// 创建新的任务调度器
    pub fn new() -> Self {
        Self { tasks: Vec::new(), next_task_seq: 0 }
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
        let now = Utc::now();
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
            next_run: Some(next_run.to_rfc3339()),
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

    /// 列出所有任务
    pub fn list_tasks(&self) -> &[ScheduledTask] {
        &self.tasks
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
}

impl Default for TaskScheduler {
    fn default() -> Self {
        Self::new()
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
        let now = Utc::now();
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
        let id = scheduler.add_interval_task(
            "循环审查".to_string(),
            "5m",
            "/review".to_string(),
            None,
        );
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
        let now = Utc::now();
        let next = schedule.next_run_after(&now);
        assert!(next > now);
        assert_eq!(next.hour(), 9);
        assert_eq!(next.minute(), 0);
    }
}
