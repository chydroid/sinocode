// =============================================================================
// SinoCode CLI - Headless 引擎归一 B5：AgentStreamEvent → HeadlessEvent 适配
// =============================================================================
//
// headless / rpc 此前在 `headless::run_turn` 手写了一整套「推理 → 工具 → 续写」
// 循环（无 hooks、无 failover、无压缩），是四前端归一后最后一处独立引擎。
// B5 改为委托 core `build_engine` + `run_turn`；本文件只做事件翻译：
//
//   core AgentStreamEvent ──► HeadlessEvent（JsonStream/rpc 的既有 wire 契约）
//
// 刻意不引入新的 HeadlessEvent 变体、不改 `run_turn` 的 6 参签名、不改
// `TurnState`，这样 main.rs 的 `-p` 与 rpc_mode.rs 的持久会话都零改动。

use std::collections::HashMap;

use sinocode_core::agent::{AgentOutput, AgentStreamEvent, ApprovalDecision};
use tokio::sync::{mpsc, oneshot};

use crate::headless::HeadlessEvent;

/// 事件泵累积的终态统计（喂给唯一的 `HeadlessEvent::Done`）。
#[derive(Default)]
pub struct TurnStats {
    pub tokens_used: usize,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub iterations: usize,
    pub success: bool,
    pub saw_error: bool,
}

/// 工具调用配对：Started 记 call_id→工具名，Result/Finished 用 id 找回。
struct PendingCall {
    tool: String,
    iteration: usize,
}

/// 把一条 core 事件翻译成 0..N 条 HeadlessEvent（写入 `sink_out`）。
///
/// B5 全量复查后始终返回 false：终止只由主任务的 `done_rx` 决定。
#[allow(clippy::too_many_arguments)]
async fn handle_event(
    ev: AgentStreamEvent,
    tool_log: &(dyn Fn(&str) + Send + Sync),
    sink_out: &mut Vec<HeadlessEvent>,
    pending: &mut HashMap<String, PendingCall>,
    iteration: &mut usize,
    stats: &mut TurnStats,
    approval_tx: &Option<mpsc::Sender<ApprovalDecision>>,
    tool_call_count: &mut usize,
    last_content: &mut String,
) -> bool {
    match ev {
        AgentStreamEvent::InferenceStart { iteration: it, .. } => {
            *iteration = it.max(1);
            sink_out.push(HeadlessEvent::InferenceStart {
                iteration: *iteration,
            });
        }
        AgentStreamEvent::IterationProgress { current, .. } => {
            if current > 0 {
                *iteration = current;
            }
        }
        AgentStreamEvent::InferenceComplete {
            content,
            prompt_tokens,
            completion_tokens,
            ..
        } => {
            *last_content = content.clone();
            if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                stats.prompt_tokens += p as usize;
                stats.completion_tokens += c as usize;
                stats.tokens_used += (p as usize) + (c as usize);
            }
            sink_out.push(HeadlessEvent::InferenceComplete {
                iteration: *iteration,
                content,
                tool_call_count: *tool_call_count,
            });
            *tool_call_count = 0;
        }
        AgentStreamEvent::ToolCallStarted {
            call_id,
            tool_name,
            arguments,
        } => {
            *tool_call_count += 1;
            pending.insert(
                call_id.clone(),
                PendingCall {
                    tool: tool_name.clone(),
                    iteration: *iteration,
                },
            );
            sink_out.push(HeadlessEvent::ToolCallStart {
                iteration: *iteration,
                tool: tool_name,
                arguments,
            });
        }
        // B4 新增：带 call_id + 结果正文，正好是 ToolCallComplete 的权威来源。
        AgentStreamEvent::ToolCallResult {
            call_id,
            content,
            success,
            duration_ms,
        } => {
            let (tool, iter) = pending
                .remove(&call_id)
                .map(|p| (p.tool, p.iteration))
                .unwrap_or_else(|| (String::new(), *iteration));
            tool_log(&format!(
                "[工具] {} - {} ({}ms)",
                tool,
                if success { "成功" } else { "失败" },
                duration_ms
            ));
            sink_out.push(HeadlessEvent::ToolCallComplete {
                iteration: iter,
                tool,
                success,
                duration_ms,
                output: content,
            });
        }
        AgentStreamEvent::ToolCallFinished {
            call_id,
            tool_name,
            success,
            duration_ms,
            error_message,
            ..
        } => {
            // 没有配对到 ToolCallResult（如审批拒绝 / 参数解析失败）时兜底。
            if let Some(p) = pending.remove(&call_id) {
                let output = error_message.unwrap_or_default();
                sink_out.push(HeadlessEvent::ToolCallComplete {
                    iteration: p.iteration,
                    tool: p.tool,
                    success,
                    duration_ms,
                    output,
                });
            } else {
                let _ = tool_name;
            }
        }
        AgentStreamEvent::ToolExecuted {
            tool_name,
            result,
            is_error,
            ..
        } => {
            // 异步/占位路径历史上没有 call_id；本事件形态不含 id 字段，
            // 按工具名找最近一张未完成卡片即可（v1.0.633 起 core 会带 id，
            // 但 headless 输出协议不暴露）。
            let iter = *iteration;
            sink_out.push(HeadlessEvent::ToolCallComplete {
                iteration: iter,
                tool: tool_name,
                success: !is_error,
                duration_ms: 0,
                output: result,
            });
        }
        // headless 无交互审批 UI：一律批准（旧手写循环从不弹审批，直接执行）。
        AgentStreamEvent::ApprovalRequired { .. } | AgentStreamEvent::PermissionRequired { .. } => {
            if let Some(tx) = approval_tx {
                let _ = tx.send(ApprovalDecision::Approved).await;
            }
        }
        AgentStreamEvent::SessionStats {
            total_input_tokens,
            total_output_tokens,
            iteration_count,
            ..
        } => {
            // SessionStats 是累计权威值，覆盖逐轮累加的估算。
            // 分项一并记录：总 token = prompt + completion，JSON/文件输出不能用
            // 总和顶替 prompt 又把 completion 写死为 0。
            stats.prompt_tokens = total_input_tokens as usize;
            stats.completion_tokens = total_output_tokens as usize;
            stats.tokens_used = (total_input_tokens + total_output_tokens) as usize;
            stats.iterations = iteration_count;
        }
        AgentStreamEvent::Warning(msg) | AgentStreamEvent::System(msg) => {
            tool_log(&msg);
        }
        AgentStreamEvent::Error(msg) => {
            // B5 全量复查：core 的 `Error` **不是**终态——工具参数纠错、超时
            // 兜底等路径会发 Error 后继续 FSM。旧实现 `return true` 会让泵提前
            // 收摊，丢掉后续 ToolCall*/InferenceComplete/Done 事件并误判失败。
            // 这里只记标志，终止完全交给主任务的 `done_rx`。
            *last_content = msg;
            stats.saw_error = true;
        }
        AgentStreamEvent::Done { output } => {
            stats.success = !matches!(output, AgentOutput::Error(_)) && !stats.saw_error;
            // 不终止：core 的 Done 在 run_inner 内发出，后面仍可能有
            // SessionStats / MessagesSynced 等尾事件；等 done_rx 统一排空。
        }
        // Token / Thinking / ToolCallDelta / MessagesSynced / CompactionPerformed /
        // CommandOutput / 计划审查 / Subagent* / 心跳 …：headless 的 JsonStream
        // wire 没有对应项（且刻意不新增变体，保持协议稳定），静默忽略。
        _ => {}
    }
    false
}

/// 运行事件泵：与 core `run_turn` 并发，主任务结束后排空尾事件再退出。
///
/// `done_rx` 由主任务在 `run_turn` 返回后发出——core 的 `Done` 在 run_inner
/// 内发、外层 `MessagesSynced` 在返回后发，不能见 `Done` 就立刻停。
pub(crate) async fn pump_events(
    mut rx: mpsc::Receiver<AgentStreamEvent>,
    sink: &(dyn Fn(&HeadlessEvent) + Send + Sync),
    tool_log: &(dyn Fn(&str) + Send + Sync),
    approval_tx: Option<mpsc::Sender<ApprovalDecision>>,
    mut done_rx: oneshot::Receiver<()>,
    stats: &mut TurnStats,
) {
    let mut pending: HashMap<String, PendingCall> = HashMap::new();
    let mut iteration = 0usize;
    let mut tool_call_count = 0usize;
    let mut last_content = String::new();
    // `done_rx` 是**唯一**终止信号：主任务在 `run_turn` 返回后发出。core 的
    // Error/Done 都不是可靠终止点（Error 可恢复、Done 之后还有尾事件），
    // 所以不因事件提前进入排空。B5 全量复查修复。
    let mut draining = false;

    loop {
        if draining {
            // 排空：主任务已结束，channel 里剩余尾事件收干净即退出。
            // event_tx 被 ToolExecutor 的 output_callback 持有 clone，channel
            // 不会自行关闭，故用短超时而非等 recv() -> None。
            match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
                Ok(Some(ev)) => {
                    let mut out = Vec::new();
                    handle_event(
                        ev,
                        tool_log,
                        &mut out,
                        &mut pending,
                        &mut iteration,
                        stats,
                        &approval_tx,
                        &mut tool_call_count,
                        &mut last_content,
                    )
                    .await;
                    flush(&out, sink);
                    continue;
                }
                _ => break,
            }
        }
        tokio::select! {
            biased;
            _ = &mut done_rx => {
                draining = true;
                continue;
            }
            maybe = rx.recv() => {
                let Some(ev) = maybe else { break };
                let mut out = Vec::new();
                handle_event(
                    ev, tool_log, &mut out, &mut pending, &mut iteration,
                    stats, &approval_tx, &mut tool_call_count, &mut last_content,
                ).await;
                flush(&out, sink);
            }
        }
    }
}

fn flush(out: &[HeadlessEvent], sink: &(dyn Fn(&HeadlessEvent) + Send + Sync)) {
    for e in out {
        sink(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_core::agent::AgentOutput;

    fn no_log(_: &str) {}
    fn no_log_fn() -> &'static (dyn Fn(&str) + Send + Sync) {
        &no_log
    }

    #[tokio::test]
    async fn inference_start_and_complete_map_to_headless_events() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut iteration = 0usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        let stop = handle_event(
            AgentStreamEvent::InferenceStart {
                model_name: Some("m".into()),
                iteration: 1,
                created_at: None,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop);
        assert!(matches!(
            out[0],
            HeadlessEvent::InferenceStart { iteration: 1 }
        ));

        out.clear();
        handle_event(
            AgentStreamEvent::InferenceComplete {
                content: "答案".into(),
                has_tool_calls: false,
                prompt_tokens: Some(10),
                completion_tokens: Some(5),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(
            &out[0],
            HeadlessEvent::InferenceComplete { content, .. } if content == "答案"
        ));
        assert_eq!(stats.tokens_used, 15);
    }

    /// B4 的 ToolCallResult 是 ToolCallComplete.output 的权威来源（带 call_id）。
    #[tokio::test]
    async fn tool_call_result_pairs_with_started_call_id() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        handle_event(
            AgentStreamEvent::ToolCallStarted {
                call_id: "c1".into(),
                tool_name: "read_file".into(),
                arguments: "{}".into(),
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(
            matches!(&out[0], HeadlessEvent::ToolCallStart { tool, .. } if tool == "read_file")
        );

        out.clear();
        handle_event(
            AgentStreamEvent::ToolCallResult {
                call_id: "c1".into(),
                content: "文件内容".into(),
                success: true,
                duration_ms: 3,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(
            &out[0],
            HeadlessEvent::ToolCallComplete { tool, success, output, .. }
                if tool == "read_file" && *success && output == "文件内容"
        ));
        assert!(pending.is_empty(), "配对后应清掉 pending");
    }

    /// 审批事件在 headless 一律自动批准（旧手写循环从不弹审批）。
    #[tokio::test]
    async fn approval_events_are_auto_approved() {
        let (atx, mut arx) = mpsc::channel(4);
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        handle_event(
            AgentStreamEvent::ApprovalRequired { tools: vec![] },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &Some(atx),
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(arx.try_recv(), Ok(ApprovalDecision::Approved)));
    }

    /// B5 全量复查：Done / Error **不再**是泵的终止信号（core 的 Error 可恢复、
    /// Done 之后还有尾事件）。它们只更新统计；泵统一由主任务 done_rx 收口。
    #[tokio::test]
    async fn done_and_error_update_stats_without_terminating_pump() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        let stop = handle_event(
            AgentStreamEvent::Done {
                output: AgentOutput::Text("好".into()),
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop, "Done 不应提前终止泵");
        assert!(stats.success);

        let stop = handle_event(
            AgentStreamEvent::Error("失败".into()),
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop, "Error 也不应提前终止泵（core 可恢复）");
        assert!(stats.saw_error);
    }
}
