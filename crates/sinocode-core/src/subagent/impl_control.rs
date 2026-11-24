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
    pub async fn wait_for_agent(&self, id: &str, timeout: Duration) -> CoreResult<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let active = {
                let agents = self.active_agents.read().await;
                agents.iter().any(|a| a.id == id)
            };
            if !active {
                return Ok(());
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
