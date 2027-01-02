// =============================================================================
// 前端事件序列化（AgentStreamEvent → AgentEventData / 扁平 JSON）
// =============================================================================

use serde::Serialize;
use std::sync::Arc;

use sinocode_core::agent::{AgentOutput, AgentStreamEvent, ToolErrorClass};

use crate::AppState;

/// 格式化数字为千分位字符串（如 1234567 -> "1,234,567"）
fn fmt_num(n: &u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut result = String::with_capacity(len + len / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(*b as char);
    }
    result
}

/// Agent 事件（推送到前端）
#[derive(Debug, Clone, Serialize)]
pub struct AgentEventData {
    /// 事件类型
    pub event_type: String,
    /// 所属会话 ID
    pub session_id: String,
    /// 事件数据
    pub data: serde_json::Value,
}

/// 构造推送给前端的 Agent 事件数据（AgentStreamEvent → AgentEventData）。
/// 主事件循环与任务完成后的排空模式共用同一构造，确保任何阶段转发的事件
/// 都携带完整字段——尤其 InferenceComplete.content（任务完成总结的权威完整
/// 正文）。v1.0.202 修复：此前排空模式对 Done/Error/SessionStats 之外的
/// 事件退化为空 data 转发，InferenceComplete 一旦落入排空窗口（任务收尾
/// 竞态），前端因 content 为空丢弃该事件，只能用丢片的 token 累积渲染，
/// 导致实时总结缺行且未格式化（重开会话从持久化事件重建才正常）。
/// R-v1.0.308：事件序列化的**唯一权威出口**。
///
/// 把 `AgentStreamEvent` 转成前端扁平事件对象 `{type, ...全字段}`。
/// 实时转发（`build_agent_event_data`）与会话重放（`get_session` / `restore_session`）
/// 全部共用本函数，保证同一事件在任何路径下字段全集完全一致——
/// 从机制上杜绝"同一事件两条序列化路径字段不一致"类问题反复出现
/// （此前实时路径漏发 error_message/created_at/source 等字段，重放路径缺失
/// 结构化字段，导致同一会话实时与重开显示不一致）。
pub(crate) fn agent_stream_event_json(event: &AgentStreamEvent) -> serde_json::Value {
    match event {
        AgentStreamEvent::User {
            content,
            images,
            created_at,
        } => serde_json::json!({
            "type": "user",
            "content": content,
            "images": images
                .iter()
                .map(|(media_type, data)| {
                    serde_json::json!({ "media_type": media_type, "data": data })
                })
                .collect::<Vec<_>>(),
            "created_at": created_at.map(|d| d.to_rfc3339()),
        }),
        AgentStreamEvent::Token(token) => serde_json::json!({
            "type": "token",
            "content": token,
        }),
        AgentStreamEvent::Thinking { content } => serde_json::json!({
            "type": "thinking",
            "content": content,
        }),
        AgentStreamEvent::StateChanged { from, to } => serde_json::json!({
            "type": "state_changed",
            "from": format!("{:?}", from),
            "to": format!("{:?}", to),
        }),
        AgentStreamEvent::InferenceComplete {
            content,
            has_tool_calls,
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cost_usd,
            context_usage_ratio,
            context_capacity,
            model_name,
            created_at,
            ..
        } => serde_json::json!({
            "type": "inference_complete",
            "content": content,
            "has_tool_calls": has_tool_calls,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "cache_read_tokens": cache_read_tokens,
            "cache_creation_tokens": cache_creation_tokens,
            "cost_usd": cost_usd,
            "context_usage_ratio": context_usage_ratio,
            "context_capacity": context_capacity,
            "model_name": model_name,
            "created_at": created_at.map(|d| d.to_rfc3339()),
        }),
        // 引擎归一 B0：流式工具参数增量（默认不发送，开启后供前端渲染预览卡片）。
        AgentStreamEvent::ToolCallDelta {
            index,
            id,
            name,
            arguments,
        } => serde_json::json!({
            "type": "tool_call_delta",
            "index": index,
            "id": id,
            "name": name,
            "arguments": arguments,
        }),
        AgentStreamEvent::ToolCallStarted {
            call_id,
            tool_name,
            arguments,
        } => serde_json::json!({
            "type": "tool_call_started",
            "call_id": call_id,
            "tool_name": tool_name,
            "arguments": arguments,
            "tool_args": arguments,
        }),
        AgentStreamEvent::ToolCallFinished {
            call_id,
            tool_name,
            success,
            duration_ms,
            error_message,
            recoverable,
        } => {
            // R-v1.0.307/308：优先透传事件自带的 recoverable 分类（断路器/工具不存在/
            // ask_user 取消等精确值）；旧会话反序列化缺该字段（default=false）时，
            // 按 error_message 用 ToolErrorClass 分类兜底，保证可恢复错误中性展示。
            // 同一逻辑实时与重放共用（此前实时路径漏发 error_message 导致失败原因
            // 无法展示，只能显示路径兜底文案，是本次修复的根因）。
            let effective_recoverable = *recoverable
                || (!success
                    && error_message
                        .as_deref()
                        .map(ToolErrorClass::from_error_message)
                        .is_some_and(|c| c.is_recoverable()));
            serde_json::json!({
                "type": "tool_call_finished",
                "call_id": call_id,
                "tool_name": tool_name,
                "success": success,
                "duration_ms": duration_ms,
                "error_message": error_message,
                "recoverable": effective_recoverable,
            })
        }
        // 引擎归一 B4：工具结果正文（TUI adapter 消费）；GUI 沿用既有的
        // ToolCallFinished/ToolExecuted 展示，此事件透传为可渲染的 JSON 备查。
        AgentStreamEvent::ToolCallResult {
            call_id,
            content,
            success,
            duration_ms,
        } => serde_json::json!({
            "type": "tool_call_result",
            "call_id": call_id,
            "content": content,
            "success": success,
            "duration_ms": duration_ms,
        }),
        AgentStreamEvent::ToolExecuted {
            call_id,
            tool_name,
            result,
            is_error,
            async_pending,
            details,
        } => serde_json::json!({
            "type": "tool_executed",
            "call_id": call_id,
            "tool_name": tool_name,
            "result": result,
            "is_error": is_error,
            "async_pending": async_pending,
            "details": details,
        }),
        AgentStreamEvent::ApprovalRequired { tools } => serde_json::json!({
            "type": "approval_required",
            "tools": tools.iter().map(|(name, risk, args)| serde_json::json!({
                "tool_name": name,
                "risk_level": risk,
                "args": args,
            })).collect::<Vec<_>>(),
        }),
        AgentStreamEvent::PermissionRequired { tools, grants } => serde_json::json!({
            "type": "permission_required",
            // 放行能力与工具列表合并成一条一条：判定权在执行器（`grant_can_unblock`
            // / `path_grant_target`），前端只负责按它门控按钮，不自己猜路径与可放行性。
            // 老事件没有 grants（长度对不上）时按旧行为处理：按钮可点、不猜路径。
            "tools": tools.iter().enumerate().map(|(i, (name, reason, args))| {
                let grant = grants.get(i);
                serde_json::json!({
                    "tool_name": name,
                    "reason": reason,
                    "args": args,
                    "can_grant": grant.map(|g| g.can_grant).unwrap_or(true),
                    "path_target": grant.and_then(|g| g.path_target.clone()),
                })
            }).collect::<Vec<_>>(),
        }),
        AgentStreamEvent::CompactionPerformed {
            messages_before,
            messages_after,
            summary,
            source,
            manual,
            ..
        } => serde_json::json!({
            "type": "compaction",
            "manual": manual,
            "content": if *manual {
                format!("上下文已压缩（{} 条消息 → {} 条消息），继续执行中...", messages_before, messages_after)
            } else {
                format!("会话上下文已自动压缩。（{} 条消息 → {} 条消息），继续执行中...", messages_before, messages_after)
            },
            "summary": summary.clone().unwrap_or_default(),
            "messages_before": messages_before,
            "messages_after": messages_after,
            // R23(#7): 透传被压缩的原始消息快照，供前端"查看被压缩的原始消息"懒加载展示
            "source": source,
        }),
        AgentStreamEvent::IterationProgress { current, max } => serde_json::json!({
            "type": "iteration_progress",
            "content": format!("迭代 {}/{}", current, max),
            "current": current,
            "max": max,
        }),
        AgentStreamEvent::TaskSteps { steps, current } => serde_json::json!({
            "type": "task_steps",
            "steps": steps,
            "current": current,
        }),
        // 目标条件快照：TODO 清单底部目标行的数据源（低频、持久化，
        // 会话恢复取最后一条）。condition=None 表示目标已清除。
        AgentStreamEvent::GoalUpdated {
            condition,
            criteria_evaluations,
        } => serde_json::json!({
            "type": "goal_updated",
            "condition": condition,
            "criteria_evaluations": criteria_evaluations,
        }),
        // 引擎归一 B0：权威历史回灌（GUI 默认收不到；收到也不当作聊天事件渲染）。
        AgentStreamEvent::MessagesSynced { .. } => serde_json::json!({
            "type": "messages_synced",
        }),
        AgentStreamEvent::Done { output } => {
            let content = match output {
                AgentOutput::Text(t) => t.clone(),
                AgentOutput::Error(e) => format!("[错误] {}", e),
                AgentOutput::ToolCalls(_) => "[工具调用]".to_string(),
                AgentOutput::ToolResult { tool_name, .. } => format!("[工具结果: {}]", tool_name),
            };
            serde_json::json!({
                "type": "done",
                "content": content,
            })
        }
        AgentStreamEvent::Error(msg) => serde_json::json!({
            "type": "error",
            "content": msg,
        }),
        AgentStreamEvent::Warning(msg) => serde_json::json!({
            "type": "warning",
            "content": msg,
        }),
        AgentStreamEvent::System(msg) => serde_json::json!({
            "type": "system",
            "content": msg,
        }),
        AgentStreamEvent::PlanGenerated { plan_path, content } => serde_json::json!({
            "type": "plan_generated",
            "plan_path": plan_path,
            "content": content,
        }),
        AgentStreamEvent::PlanApproved { steps } => serde_json::json!({
            "type": "plan_approved",
            "content": format!("计划已批准，{} 个步骤", steps),
            "steps": steps,
        }),
        AgentStreamEvent::PlanRejected => serde_json::json!({
            "type": "plan_rejected",
            "content": "计划已拒绝",
        }),
        AgentStreamEvent::ReviewStarted { dimension } => serde_json::json!({
            "type": "review_started",
            "content": format!("审查开始: {}", dimension),
            "dimension": dimension,
        }),
        AgentStreamEvent::ReviewCompleted {
            dimension,
            score,
            issue_count,
        } => serde_json::json!({
            "type": "review_completed",
            "content": format!("审查完成: {} (评分: {}, 问题: {})", dimension, score, issue_count),
            "dimension": dimension,
            "score": score,
            "issue_count": issue_count,
        }),
        AgentStreamEvent::ReviewSummary { markdown } => serde_json::json!({
            "type": "review_summary",
            "markdown": markdown,
        }),
        AgentStreamEvent::SimplifyStarted { file_path } => serde_json::json!({
            "type": "simplify_started",
            "content": format!("简化分析开始: {}", file_path),
            "file_path": file_path,
        }),
        AgentStreamEvent::SimplifyCompleted {
            file_path,
            suggestion_count,
            lines_savable,
        } => serde_json::json!({
            "type": "simplify_completed",
            "content": format!("简化分析完成: {} (建议: {}, 可节省: {} 行)", file_path, suggestion_count, lines_savable),
            "file_path": file_path,
            "suggestion_count": suggestion_count,
            "lines_savable": lines_savable,
        }),
        AgentStreamEvent::CommandOutput { stream_type, line } => serde_json::json!({
            "type": "command_output",
            "content": line,
            "stream_type": stream_type,
            "line": line,
        }),
        AgentStreamEvent::RuleTriggered {
            rule_name,
            matched_text,
            reminder,
            trigger_count,
        } => serde_json::json!({
            "type": "rule_triggered",
            "content": format!("规则 '{}' 触发（第{}次）: {}", rule_name, trigger_count, reminder),
            "rule_name": rule_name,
            "matched_text": matched_text,
            "reminder": reminder,
            "trigger_count": trigger_count,
        }),
        AgentStreamEvent::SessionStats {
            total_input_tokens,
            total_output_tokens,
            total_cost_usd,
            tool_call_count,
            per_tool_token_stats: _,
            iteration_count,
            elapsed_duration_ms,
        } => {
            let elapsed_str = if *elapsed_duration_ms > 0 {
                let total_secs = elapsed_duration_ms / 1000;
                let mins = total_secs / 60;
                let secs = total_secs % 60;
                format!("，任务耗时：{}分{}秒", mins, secs)
            } else {
                String::new()
            };
            serde_json::json!({
                "type": "session_stats",
                "content": format!("📊 本轮对话：输入{} / 输出{} tokens，估费¥{:.4}，{} 次工具调用、{} 轮迭代{}", fmt_num(total_input_tokens), fmt_num(total_output_tokens), total_cost_usd, tool_call_count, iteration_count, elapsed_str),
                "total_input_tokens": total_input_tokens,
                "total_output_tokens": total_output_tokens,
                "total_cost_usd": total_cost_usd,
                "tool_call_count": tool_call_count,
                "iteration_count": iteration_count,
                "elapsed_duration_ms": elapsed_duration_ms,
            })
        }
        AgentStreamEvent::InferenceStart {
            model_name,
            iteration,
            ..
        } => serde_json::json!({
            "type": "inference_start",
            "model_name": model_name,
            "iteration": iteration,
        }),
        AgentStreamEvent::StreamKeepalive { timestamp } => serde_json::json!({
            "type": "stream_keepalive",
            "timestamp": timestamp,
        }),
        // v1.0.433：并行子代理运行期进度。整批 run_subagents_parallel 结束前不发
        // tool_call_finished，前端那张卡片会一直停在「运行中...」；这两个事件
        // 把「谁跑完了 / 谁在干什么」实时推给前端（挂载到工具卡片内部，不新增消息）。
        AgentStreamEvent::SubagentProgress {
            name,
            completed,
            total,
            success,
            detail,
        } => serde_json::json!({
            "type": "subagent_progress",
            "name": name,
            "completed": completed,
            "total": total,
            "success": success,
            "detail": detail,
        }),
        AgentStreamEvent::SubagentStep {
            name,
            completed,
            total,
            action,
        } => serde_json::json!({
            "type": "subagent_step",
            "name": name,
            "completed": completed,
            "total": total,
            "action": action,
        }),
    }
}

/// 构造推送给前端的 Agent 事件数据（AgentStreamEvent → AgentEventData）。
/// 主事件循环与任务完成后的排空模式共用同一构造，确保任何阶段转发的事件
/// 都携带完整字段——尤其 InferenceComplete.content（任务完成总结的权威完整
/// 正文）。v1.0.202 修复：此前排空模式对 Done/Error/SessionStats 之外的
/// 事件退化为空 data 转发，InferenceComplete 一旦落入排空窗口（任务收尾
/// 竞态），前端因 content 为空丢弃该事件，只能用丢片的 token 累积渲染，
/// 导致实时总结缺行且未格式化（重开会话从持久化事件重建才正常）。
/// R-v1.0.308：字段全集统一取自 agent_stream_event_json，实时与重放不再漂移。
pub(crate) fn build_agent_event_data(session_id: &str, event: &AgentStreamEvent) -> AgentEventData {
    let mut value = agent_stream_event_json(event);
    let event_type = value
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("event")
        .to_string();
    if let serde_json::Value::Object(map) = &mut value {
        map.remove("type");
    }
    AgentEventData {
        session_id: session_id.to_string(),
        event_type,
        data: value,
    }
}

/// v1.0.410：在 GUI 层异步触发 Observer 类生命周期 hook（fire-and-forget）。
///
/// 用于 SessionStart/SessionStop 等发生在「两个 AgentLoop 之间」、core agent
/// 无法自行感知的事件（如新建/切换/加载会话）。hook 命令执行不阻塞会话操作，
/// 失败仅记录日志。
pub(crate) fn spawn_lifecycle_hook(
    app_state: &Arc<AppState>,
    event: sinocode_plugins::hooks::HookEvent,
    session_id: Option<String>,
) {
    let runtime = app_state.plugin_runtime.clone();
    tauri::async_runtime::spawn(async move {
        let manager = {
            let rt = runtime.read().await;
            rt.hook_manager().clone()
        };
        let mut context = sinocode_plugins::hooks::HookContext::new(event.clone());
        context.session_id = session_id;
        let results = {
            let hm = manager.read().await;
            hm.execute_hooks(event.clone(), &context).await
        };
        for r in &results {
            if !r.proceed {
                tracing::warn!(
                    "{:?} hook proceed=false（Observer，不阻断）: {}",
                    event,
                    r.reason.as_deref().unwrap_or("")
                );
            }
        }
    });
}
