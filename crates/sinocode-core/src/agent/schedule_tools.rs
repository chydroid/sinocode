// =============================================================================
// SinoCode Core - 模型可见的定时任务工具（DSH schedule_* 对标）
// =============================================================================
//
// 复用点：core 已有 `TaskScheduler`（到期判定 + 状态推进）与宿主 REPL 的空闲
// 泵（真正执行）。本模块不新造调度器，只把登记/查询/取消暴露给模型，并把
// AgentLoop 与宿主持有的调度器**共享同一个 Arc<Mutex<_>>**：模型创建的任务
// 必须能被 REPL 泵到点执行，否则就是死代码。
//
// 边界：GUI/TUI 没有常驻调度器，`scheduler` 为 None 时五个工具统一优雅失败，
// 并明确告知宿主能力，避免模型误判"任务已登记"。
// =============================================================================

use super::*;
use crate::scheduler::ScheduleMode;
use sinocode_tools::error::ToolResult;
use sinocode_tools::types::ToolExecutionResult;

/// 是否是定时任务工具（AgentLoop 拦截分派用）。
pub(crate) fn is_schedule_tool(name: &str) -> bool {
    matches!(
        name,
        "schedule_create" | "schedule_edit" | "schedule_list" | "schedule_view" | "schedule_cancel"
    )
}

fn schedule_label(mode: &ScheduleMode) -> String {
    match mode {
        ScheduleMode::Cron { expression } => format!("cron {expression}"),
        ScheduleMode::Interval {
            description,
            seconds,
        } => format!("interval {description} ({seconds}s)"),
        ScheduleMode::Once { delay_seconds } => format!("once {delay_seconds}s"),
    }
}

impl AgentLoop {
    /// 执行定时任务工具。
    pub(crate) async fn execute_schedule_tool(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let Some(scheduler) = self.scheduler.clone() else {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                "当前宿主没有常驻任务调度器（仅 REPL 支持 schedule_*）；请用系统计划任务，或在终端运行 sinocode REPL 后再登记。",
            ));
        };

        match tool_name {
            "schedule_create" => {
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let (Some(name), Some(command)) = (name, command) else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "schedule_create 需要非空 name 与 command",
                    ));
                };
                let cron = args
                    .get("cron")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let interval = args
                    .get("interval")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let delay_secs = args
                    .get("delay_secs")
                    .and_then(|v| v.as_u64())
                    .filter(|n| *n > 0);
                let specified =
                    cron.is_some() as u8 + interval.is_some() as u8 + delay_secs.is_some() as u8;
                if specified != 1 {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "cron / interval / delay_secs 必须且只能提供一个",
                    ));
                }

                let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                let result = if let Some(cron) = cron {
                    guard.add_cron_task(name.to_string(), cron, command.to_string(), None)
                } else if let Some(interval) = interval {
                    guard.add_interval_task(name.to_string(), interval, command.to_string(), None)
                } else {
                    guard.add_once_task(
                        name.to_string(),
                        delay_secs.expect("specified == 1"),
                        command.to_string(),
                        None,
                    )
                };
                match result {
                    Ok(id) => {
                        let next_run = guard
                            .list_tasks()
                            .iter()
                            .find(|t| t.id == id)
                            .and_then(|t| t.next_run.clone());
                        Ok(ToolExecutionResult::success(
                            tool_name,
                            format!("已登记任务 {id}（{name}），下次执行: {next_run:?}"),
                        )
                        .with_structured_content(
                            serde_json::json!({ "id": id, "name": name, "next_run": next_run }),
                        ))
                    }
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            "schedule_list" => {
                let guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                let tasks = guard.list_tasks();
                if tasks.is_empty() {
                    return Ok(ToolExecutionResult::success(
                        tool_name,
                        "当前没有已登记的定时任务。",
                    )
                    .with_structured_content(serde_json::json!({ "tasks": [] })));
                }
                let mut text = format!("已登记 {} 个定时任务：\n", tasks.len());
                for task in tasks {
                    text.push_str(&format!(
                        "- {} | {} | {} | {} | enabled={} | runs={}\n",
                        task.id,
                        task.name,
                        schedule_label(&task.schedule),
                        task.next_run.as_deref().unwrap_or("-"),
                        task.enabled,
                        task.run_count
                    ));
                }
                Ok(ToolExecutionResult::success(tool_name, text)
                    .with_structured_content(serde_json::json!({ "tasks": tasks })))
            }
            "schedule_view" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                match guard.list_tasks().iter().find(|t| t.id == id) {
                    Some(task) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!(
                            "{} | {} | {} | command={} | enabled={} | next_run={:?} | last_run={:?} | runs={}",
                            task.id,
                            task.name,
                            schedule_label(&task.schedule),
                            task.command,
                            task.enabled,
                            task.next_run,
                            task.last_run,
                            task.run_count
                        ),
                    )
                    .with_structured_content(serde_json::json!({ "task": task }))),
                    None => Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!("未找到任务 {id}；可用 schedule_list 确认 id"),
                    )),
                }
            }
            "schedule_edit" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let enabled = args.get("enabled").and_then(|v| v.as_bool());
                if name.is_none() && command.is_none() && enabled.is_none() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "schedule_edit 至少需要 name / command / enabled 之一",
                    ));
                }
                let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                if guard.update_task(id, name, command, enabled) {
                    Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("任务 {id} 已更新"),
                    ))
                } else {
                    Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!("未找到任务 {id}；可用 schedule_list 确认 id"),
                    ))
                }
            }
            "schedule_cancel" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                if guard.remove_task(id) {
                    Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("已取消任务 {id}"),
                    ))
                } else {
                    Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!("未找到任务 {id}；可用 schedule_list 确认 id"),
                    ))
                }
            }
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的定时任务工具: {other}"),
            )),
        }
    }
}
