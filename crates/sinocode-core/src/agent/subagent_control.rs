// =============================================================================
// SinoCode Core - 模型可见的子代理控制工具
// =============================================================================
//
// 对照 DSH 的 `list_agents` / `send_message` / `wait_agent` / `interrupt_agent`。
// 全部复用已有机制，不新造调度器：
// - `SubagentManager::list_active`（已有）→ list_agents
// - `SubagentManager::send_message`（新增，挂在内联循环的收件箱上）→ send_message
// - `active_agents` 活跃表（已有）→ wait_agent
// - `SubagentManager::cancel` + 取消令牌（已有）→ interrupt_agent
//
// 这些工具在 AgentLoop 层拦截（与 run_subagents_parallel / memory_* 同构），
// 因为 SubagentManager 只存在于 core，tools crate 拿不到它。

use super::*;
use crate::subagent::AgentWaitOutcome;
use sinocode_tools::error::ToolResult;
use sinocode_tools::types::ToolExecutionResult;
use std::time::Duration;

/// 是否是子代理控制工具（AgentLoop 拦截分派用）
pub(crate) fn is_subagent_control_tool(name: &str) -> bool {
    matches!(
        name,
        "list_agents" | "send_message" | "wait_agent" | "interrupt_agent"
    )
}

impl AgentLoop {
    /// 执行子代理控制工具
    pub(crate) async fn execute_agent_control_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let Some(manager) = self.subagent_manager.as_ref() else {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                "子代理未启用（当前 AgentLoop 没有 SubagentManager），无法使用该工具",
            ));
        };

        match tool_name {
            "list_agents" => {
                let agents = manager.list_active().await;
                // 对标 DSH `list_agents` 的 `{ running, limit, agents }`：
                // running 是活跃槽位，limit 是并发上限；容量是观测值而非预留值。
                // 边界：只统计本地 SubagentManager 活跃表，不含跨进程子代理。
                let running = manager.active_count().await;
                let limit = manager.max_concurrent();
                let capacity = format!("子代理容量: {running}/{limit}（running/limit）");
                // v1.0.565：活跃表只反映**推理 worker 槽位**。批次墙钟到点后 worker
                // 会被 abort 并从活跃表移除，但 `collect_subagent_batch` 可能还要做
                // 汇总/任务图收尾；此时 `read_tool_result(批次id)` 仍显示「运行中 k/N」。
                // 若 list_agents 只报 0/4，父代理会误判「所有结果都拿不到」而提前
                // 结束会话（2026-11-28 10:32 会话实证）。这里把仍在运行的批次作为
                // 一条虚拟条目并列展示，口径与 read_tool_result 一致。
                let running_batches: Vec<_> =
                    sinocode_tools::tool_result_store::list_running_batches()
                        .into_iter()
                        .map(|b| {
                            serde_json::json!({
                                "batch_id": b.batch_id,
                                "completed": b.completed_count(),
                                "total": b.total_count(),
                                "elapsed_secs": b.elapsed_secs,
                            })
                        })
                        .collect();
                if agents.is_empty() {
                    if !running_batches.is_empty() {
                        let mut text = format!(
                            "{capacity}\n没有运行中的子代理槽位，但仍有 {} 个批次在后台收尾：\n",
                            running_batches.len()
                        );
                        for batch in &running_batches {
                            text.push_str(&format!(
                                "- 批次 {}：已完成 {}/{}；取回键 read_tool_result(tool_call_id=\"{}\")。\n",
                                batch["batch_id"].as_str().unwrap_or("?"),
                                batch["completed"],
                                batch["total"],
                                batch["batch_id"].as_str().unwrap_or("?")
                            ));
                        }
                        text.push_str("请等待自动回填或取回已完成子代理结论，勿据此结束会话。\n");
                        return Ok(ToolExecutionResult::success(tool_name, text).with_structured_content(
                            serde_json::json!({ "running": running, "limit": limit, "agents": [], "running_batches": running_batches }),
                        ));
                    }
                    return Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("{capacity}\n当前没有运行中的子代理。"),
                    )
                    .with_structured_content(
                        serde_json::json!({ "running": running, "limit": limit, "agents": [] }),
                    ));
                }
                let mut text = format!("{capacity}\n运行中的子代理 {} 个：\n", agents.len());
                for agent in &agents {
                    text.push_str(&format!(
                        "- {} | {} | {:?} | 嵌套深度 {}\n",
                        agent.id, agent.name, agent.status, agent.nesting_level
                    ));
                }
                if !running_batches.is_empty() {
                    text.push_str(&format!(
                        "另有 {} 个批次在后台收尾：\n",
                        running_batches.len()
                    ));
                    for batch in &running_batches {
                        text.push_str(&format!(
                            "- 批次 {}：已完成 {}/{}；取回键 read_tool_result(tool_call_id=\"{}\")。\n",
                            batch["batch_id"].as_str().unwrap_or("?"),
                            batch["completed"],
                            batch["total"],
                            batch["batch_id"].as_str().unwrap_or("?")
                        ));
                    }
                }
                Ok(
                    ToolExecutionResult::success(tool_name, text).with_structured_content(
                        serde_json::json!({ "running": running, "limit": limit, "agents": agents, "running_batches": running_batches }),
                    ),
                )
            }
            "send_message" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let message = args.get("message").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() || message.trim().is_empty() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "send_message 需要非空的 id 与 message",
                    ));
                }
                match manager.send_message(id, message) {
                    Ok(()) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("已把补充消息投递给子代理 {id}，将在它下一轮推理前生效。"),
                    )),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e.to_string())),
                }
            }
            "wait_agent" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "wait_agent 需要 id",
                    ));
                }
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(60)
                    .clamp(1, 600);
                match manager
                    .wait_for_agent(id, Duration::from_secs(timeout_secs))
                    .await
                {
                    Ok(AgentWaitOutcome::Finished) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("子代理 {id} 已结束。"),
                    )),
                    Ok(AgentWaitOutcome::NotActive) => {
                        // 不能报「已结束」：id 拼错 / Fork 模式 / 早已清理时
                        // 模型会基于假前提继续。给出当前活跃 id 让它自我纠正。
                        let live: Vec<String> = manager
                            .list_active()
                            .await
                            .into_iter()
                            .map(|a| a.id)
                            .collect();
                        Ok(ToolExecutionResult::failure(
                            tool_name,
                            format!(
                                "子代理 {id} 不在活跃表中（可能 id 有误、已结束被清理，或使用 Fork 模式）。当前活跃 id: {:?}；可用 list_agents 确认。",
                                live
                            ),
                        ))
                    }
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e.to_string())),
                }
            }
            "interrupt_agent" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "interrupt_agent 需要 id",
                    ));
                }
                match manager.cancel(id).await {
                    Ok(()) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("已中断子代理 {id}（取消令牌已触发）。"),
                    )),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e.to_string())),
                }
            }
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的子代理控制工具: {other}"),
            )),
        }
    }
}
