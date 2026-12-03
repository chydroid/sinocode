// =============================================================================
// SinoCode CLI - 定时任务管理子命令
// =============================================================================
//
// 该命令不是新的模型工具：按需 Skill 指导模型用已有的 `run_command` 调用
// `sinocode schedule add|loop|once|list|remove|toggle`，写同一份用户级任务表。

use crate::cli_args::ScheduleAction;
use sinocode_core::scheduler::{ScheduleMode, TaskScheduler};

fn describe(mode: &ScheduleMode) -> String {
    match mode {
        ScheduleMode::Cron { expression } => format!("cron {expression}"),
        ScheduleMode::Interval { description, .. } => format!("interval {description}"),
        ScheduleMode::Once { delay_seconds } => format!("once {delay_seconds}s"),
    }
}

pub(crate) fn handle_schedule(action: ScheduleAction) -> anyhow::Result<()> {
    let mut scheduler = TaskScheduler::load_user();
    match action {
        ScheduleAction::Add {
            name,
            cron,
            command,
        } => {
            let id = scheduler
                .add_cron_task(name, &cron, command, None)
                .map_err(anyhow::Error::msg)?;
            println!("已添加定时任务 {id}");
        }
        ScheduleAction::Loop {
            name,
            interval,
            command,
        } => {
            let id = scheduler
                .add_interval_task(name, &interval, command, None)
                .map_err(anyhow::Error::msg)?;
            println!("已添加循环任务 {id}");
        }
        ScheduleAction::Once {
            name,
            delay_secs,
            command,
        } => {
            let id = scheduler
                .add_once_task(name, delay_secs, command, None)
                .map_err(anyhow::Error::msg)?;
            println!("已添加一次性任务 {id}");
        }
        ScheduleAction::List => {
            let tasks = scheduler.list_tasks();
            if tasks.is_empty() {
                println!("当前没有定时任务");
                return Ok(());
            }
            for task in tasks {
                println!(
                    "{} | {} | {} | command={} | enabled={} | next_run={:?} | runs={}",
                    task.id,
                    task.name,
                    describe(&task.schedule),
                    task.command,
                    task.enabled,
                    task.next_run,
                    task.run_count
                );
            }
        }
        ScheduleAction::Remove { id } => {
            if scheduler.remove_task(&id) {
                println!("已删除任务 {id}");
            } else {
                println!("未找到任务 {id}");
            }
        }
        ScheduleAction::Toggle { id } => {
            if scheduler.toggle_task(&id) {
                println!("已切换任务 {id}");
            } else {
                println!("未找到任务 {id}");
            }
        }
    }
    Ok(())
}
