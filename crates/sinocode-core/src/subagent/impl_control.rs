// =============================================================================
// SinoCode Core - Subagent 父→子控制面（消息 / 等待 / 中断）
// =============================================================================
//
// 复用现有三件套，不另造并行实现：
// - `active_agents` + `ActiveAgentGuard`：谁在跑、何时结束（list/wait）
// - `ActiveSubagent.cancellation_token`：中断（interrupt）
// - 新增一条 per-agent 无界通道：父代理补充消息（send_message）
//
// 边界：只有 `Inline` 模式有活通道。`Fork` 是进程隔离，父进程拿不到子进程
// 的内部循环，`send_message` 会明确报「不支持」，而不是静默丢消息。
// =============================================================================

use super::*;
use std::time::Duration;

/// `wait_agent` 的结果：区分「真的等到结束」与「id 根本不在活跃表」。
///
/// 后者可能是 id 拼错、Fork 模式（父进程没有活通道）、或早已结束被清理。
/// 不能当成成功，否则模型会基于「子代理已完成」的假前提继续。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentWaitOutcome {
    /// 调用时 id 在活跃表中，现已结束
    Finished,
    /// 调用时 id 不在活跃表中
    NotActive,
}

impl SubagentManager {
    /// 注册一个父→子收件箱（仅 Inline 模式调用）
    pub(super) fn register_inbox(&self, id: &str) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        if let Ok(mut map) = self.inboxes.lock() {
            map.insert(id.to_string(), tx);
        }
        if let Ok(mut map) = self.inbox_receivers.lock() {
            map.insert(id.to_string(), rx);
        }
    }

    /// 子代理循环启动时取走收件端（每个子代理只取一次）
    pub(super) fn take_inbox(
        &self,
        id: &str,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<String>> {
        self.inbox_receivers
            .lock()
            .ok()
            .and_then(|mut map| map.remove(id))
    }

    /// 给运行中的子代理发送一条补充消息。
    ///
    /// 消息会在子代理下一轮推理前以 user 身份注入历史；不是"打断当前推理"，
    /// 因此不会破坏 tool_call/tool_result 配对。
    pub fn send_message(&self, id: &str, message: &str) -> CoreResult<()> {
        if message.trim().is_empty() {
            return Err(CoreError::Internal("消息内容不能为空".to_string()));
        }
        let sender = self
            .inboxes
            .lock()
            .ok()
            .and_then(|map| map.get(id).cloned());
        match sender {
            Some(tx) => tx.send(message.to_string()).map_err(|_| {
                CoreError::Internal(format!("子代理 {} 已结束，消息未送达（收件端已关闭）", id))
            }),
            None => Err(CoreError::Internal(format!(
                "子代理 {} 不存在、已完成，或使用 Fork 进程模式（不支持消息）",
                id
            ))),
        }
    }

    /// 等待指定子代理结束（从活跃表消失）或超时。
    ///
    /// v1.0.596 修正：区分「调用时确实在跑、后来结束」与「调用时就不在活跃表」。
    /// 旧实现对两者都返回 `Ok(())`，模型拼错 id（或 Fork 模式从未入表）时会收到
    /// 「已结束」的假成功，基于错误前提继续。现在后者返回 `NotActive`，
    /// 由工具层给出活跃 id 列表，让模型自我纠正。
    pub async fn wait_for_agent(
        &self,
        id: &str,
        timeout: Duration,
    ) -> CoreResult<AgentWaitOutcome> {
        {
            let agents = self.active_agents.read().await;
            if !agents.iter().any(|a| a.id == id) {
                return Ok(AgentWaitOutcome::NotActive);
            }
        }

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let active = {
                let agents = self.active_agents.read().await;
                agents.iter().any(|a| a.id == id)
            };
            if !active {
                return Ok(AgentWaitOutcome::Finished);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::Internal(format!(
                    "等待子代理 {} 超时（{} 秒）",
                    id,
                    timeout.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
