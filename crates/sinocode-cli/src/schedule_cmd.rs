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

/// 登记任务后按需打上来源渠道标记（渠道回合创建的任务到点回到原渠道）。
///
/// 渠道名收窄到已知取值：拼错的名字会让宿主匹配不到回渠道路径，任务静默
/// 退化成「在 GUI 窗口里跑」。未知名字直接忽略并提示，不用它污染任务表。
fn tag_channel(scheduler: &mut TaskScheduler, id: &str, channel: Option<String>) {
    let Some(raw) = channel else {
        return;
    };
    let name = raw.trim().to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "feishu" | "dingtalk" | "wecom" | "qq" | "clawbot"
    ) {
        if !scheduler.set_task_channel(id, Some(name.clone())) {
            eprintln!("[警告] 任务 {id} 打渠道标记失败（任务未找到）");
        }
        println!("来源渠道: {name}（到点结果将回发该渠道）");
    } else {
        eprintln!("[警告] 未知渠道 '{raw}'，已忽略（可用 feishu/dingtalk/wecom/qq/clawbot）");
    }
}

pub(crate) fn handle_schedule(action: ScheduleAction) -> anyhow::Result<()> {
    let mut scheduler = TaskScheduler::load_user();
    match action {
        ScheduleAction::Add {
            name,
            cron,
            command,
            channel,
            new_session,
        } => {
            let id = scheduler
                .add_cron_task_ex(name, &cron, command, None, new_session)
                .map_err(anyhow::Error::msg)?;
            tag_channel(&mut scheduler, &id, channel);
            println!("已添加定时任务 {id}");
        }
        ScheduleAction::Loop {
            name,
            interval,
            command,
            channel,
            new_session,
        } => {
            let id = scheduler
                .add_interval_task_ex(name, &interval, command, None, new_session)
                .map_err(anyhow::Error::msg)?;
            tag_channel(&mut scheduler, &id, channel);
            println!("已添加循环任务 {id}");
        }
        ScheduleAction::Once {
            name,
            delay_secs,
            command,
            channel,
            new_session,
        } => {
            let id = scheduler
                .add_once_task_ex(name, delay_secs, command, None, new_session)
                .map_err(anyhow::Error::msg)?;
            tag_channel(&mut scheduler, &id, channel);
            println!("已添加一次性任务 {id}");
        }
        ScheduleAction::List => {
            let tasks = scheduler.list_tasks();
            if tasks.is_empty() {
                println!("当前没有定时任务");
                return Ok(());
            }
            for task in tasks {
                let extra = {
                    let mut parts = Vec::new();
                    if task.new_session {
                        parts.push("new_session".to_string());
                    }
                    if let Some(ch) = &task.channel {
                        parts.push(format!("channel={ch}"));
                    }
                    if parts.is_empty() {
                        String::new()
                    } else {
                        format!(" | {}", parts.join(" | "))
                    }
                };
                println!(
                    "{} | {} | {} | command={} | enabled={} | next_run={:?} | runs={} | last={}{}",
                    task.id,
                    task.name,
                    describe(&task.schedule),
                    task.command,
                    task.enabled,
                    task.next_run,
                    task.run_count,
                    match &task.last_delivery {
                        Some(r) => match &r.detail {
                            Some(d) => format!("{}@{}({})", r.outcome.label(), r.at, d),
                            None => format!("{}@{}", r.outcome.label(), r.at),
                        },
                        None => "never".to_string(),
                    },
                    extra
                );
            }
        }
        ScheduleAction::History { id } => {
            let history = scheduler
                .list_tasks()
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.delivery_history.clone());
            let Some(history) = history else {
                println!("未找到任务 {id}");
                return Ok(());
            };
            if history.is_empty() {
                println!("任务 {id} 还没有投递回执（未触发过，或旧版本宿主未回写）");
                return Ok(());
            }
            println!("任务 {id} 最近 {} 次投递（最新在前）：", history.len());
            for r in history {
                match r.detail {
                    Some(d) => println!("  {} {} {}", r.at, r.outcome.label(), d),
                    None => println!("  {} {}", r.at, r.outcome.label()),
                }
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
            // `toggle_task` 返回的是**切换后的启用状态**，不是「是否找到」：
            // 停用一个启用中的任务会返回 false。直接拿它当命中标志会把「已停用」
            // 误报成「未找到任务」。先判定命中，再回显新状态（与 TUI
            // `/schedule toggle` 同口径）。
            if !scheduler.list_tasks().iter().any(|t| t.id == id) {
                println!("未找到任务 {id}");
            } else {
                let enabled = scheduler.toggle_task(&id);
                println!("任务 {id} 已{}", if enabled { "启用" } else { "停用" });
            }
        }
    }
    Ok(())
}
