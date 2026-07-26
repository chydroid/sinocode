// =============================================================================
// 状态：publish 端已全面接入（subscribe 端暂未接入消费方）
// =============================================================================
// R10-DEEP-015 更新：所有 9 个事件的 publish_* 便捷函数现已被生产代码调用：
//   - publish_tool_started / publish_tool_completed  → agent.rs 工具执行路径
//   - publish_session_started / publish_session_ended → agent.rs 会话生命周期
//   - publish_file_touched                           → agent.rs::record_file_activity
//   - publish_context_compacted                      → agent.rs::step_compact / force_compact_context
//   - publish_mission_status_changed                 → mission.rs::set_status / set_blocked
//   - publish_error                                  → agent.rs 主循环 6 个错误分支
//   - publish_custom                                 → 保留给业务侧自定义事件
//
// subscribe 端仍未被任何模块消费，事件因 subscriber_count == 0 在 publish 中被丢弃
// （debug 日志会记录"无订阅者"）。这是预期行为，作为基础设施储备，待未来 GUI
// 日志面板、消费统计看板等模块接入 subscribe 后即可消费事件流。
// =============================================================================
// CnCoder Core - 统一事件总线 (Event Bus)
// =============================================================================
// 借鉴 jcode `bus`：
// - 定义统一的事件类型体系，供多模块发布订阅
// - 进程级广播通道，支持多个订阅者
// - 解耦模块间的事件通知，替代各模块自定义回调
//
// 解决的问题：
//   现有代码各模块各自定义回调（如 AgentStreamEvent、HookEvent 等），
//   缺乏统一的事件总线，难以实现跨模块的实时通知和审计。
//   本模块提供 Pub/Sub 模式的事件总线，作为后续多项特性的底座。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::Instant;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// 事件总线通道容量（超出后旧事件被丢弃）
const CHANNEL_CAPACITY: usize = 1024;

/// 进程级全局事件总线
static BUS: Mutex<Option<EventBusInner>> = Mutex::new(None);

struct EventBusInner {
    /// 广播发送端
    sender: broadcast::Sender<BusEvent>,
}

/// CONC-BUG-006 修复：Mutex 中毒恢复。原代码在任意订阅者回调 panic 后会导致
/// 后续所有 publish/subscribe 调用级联 panic，整个事件总线瘫痪。
/// 改为 `into_inner()` 恢复。
fn lock_bus() -> std::sync::MutexGuard<'static, Option<EventBusInner>> {
    BUS.lock().unwrap_or_else(|e| e.into_inner())
}

fn ensure_init() {
    let mut bus = lock_bus();
    if bus.is_none() {
        let (sender, _) = broadcast::channel(CHANNEL_CAPACITY);
        *bus = Some(EventBusInner { sender });
    }
}

/// 事件类型（借鉴 jcode `ToolEvent` / `TodoEvent` / `FileOp` 等）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BusEvent {
    /// 工具执行事件（借鉴 jcode `ToolEvent`）
    ToolStarted {
        session_id: String,
        tool_call_id: String,
        tool_name: String,
        timestamp: String,
    },
    ToolCompleted {
        session_id: String,
        tool_call_id: String,
        tool_name: String,
        success: bool,
        duration_ms: u64,
        timestamp: String,
    },
    /// 文件操作事件（借鉴 jcode `FileOp` / `FileTouch`）
    FileTouched {
        session_id: String,
        path: String,
        op: FileOp,
        timestamp: String,
    },
    /// 会话事件
    SessionStarted {
        session_id: String,
        timestamp: String,
    },
    SessionEnded {
        session_id: String,
        reason: SessionEndReason,
        timestamp: String,
    },
    /// 上下文压缩事件
    ContextCompacted {
        session_id: String,
        messages_removed: usize,
        summary_len: usize,
        timestamp: String,
    },
    /// 使命状态变更事件
    MissionStatusChanged {
        session_id: String,
        from: String,
        to: String,
        timestamp: String,
    },
    /// 错误事件
    ErrorOccurred {
        session_id: String,
        error_type: String,
        message: String,
        timestamp: String,
    },
    /// 自定义事件（扩展用）
    Custom {
        session_id: String,
        name: String,
        payload: serde_json::Value,
        timestamp: String,
    },
}

/// 文件操作类型（借鉴 jcode `FileOp`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileOp {
    Read,
    Write,
    Edit,
    Delete,
}

/// 会话结束原因
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndReason {
    Completed,
    Cancelled,
    Crashed,
    Timeout,
}

/// 订阅句柄
pub struct Subscription {
    rx: broadcast::Receiver<BusEvent>,
    created_at: Instant,
}

impl Subscription {
    /// 异步接收下一个事件
    pub async fn recv(&mut self) -> Option<BusEvent> {
        match self.rx.recv().await {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Closed) => None,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                warn!("EventBus 订阅者落后 {} 个事件", n);
                // 继续接收，跳过落后的事件
                self.rx.recv().await.ok()
            }
        }
    }

    /// 尝试同步接收（非阻塞）
    pub fn try_recv(&mut self) -> Option<BusEvent> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(_) => None,
        }
    }

    /// 订阅已存活时间
    pub fn elapsed(&self) -> std::time::Duration {
        self.created_at.elapsed()
    }
}

/// 发布事件（借鉴 jcode Pub/Sub 模式）
///
/// 所有订阅者都会收到事件副本。无订阅者时事件被丢弃。
pub fn publish(event: BusEvent) {
    ensure_init();
    let bus = lock_bus();
    if let Some(bus) = bus.as_ref() {
        let subscriber_count = bus.sender.receiver_count();
        if subscriber_count == 0 {
            debug!("EventBus 事件 {:?} 无订阅者，事件被丢弃", event);
            return;
        }
        match bus.sender.send(event) {
            Ok(n) => {
                debug!("EventBus 事件已发送给 {} 个订阅者", n);
            }
            Err(_) => {
                // 无订阅者，正常情况
            }
        }
    }
}

/// 订阅事件总线（借鉴 jcode Pub/Sub 模式）
///
/// 返回订阅句柄，可通过 `recv()` 接收事件。
/// 可同时存在多个订阅者。
pub fn subscribe() -> Subscription {
    ensure_init();
    let bus = lock_bus();
    let rx = bus.as_ref().unwrap().sender.subscribe();
    debug!("EventBus 新订阅者，当前订阅者数: {}", rx.len());
    Subscription {
        rx,
        created_at: Instant::now(),
    }
}

/// 获取当前订阅者数量
pub fn subscriber_count() -> usize {
    let bus = lock_bus();
    bus.as_ref().map(|b| b.sender.receiver_count()).unwrap_or(0)
}

/// 便捷发布函数：工具开始
pub fn publish_tool_started(session_id: &str, tool_call_id: &str, tool_name: &str) {
    publish(BusEvent::ToolStarted {
        session_id: session_id.to_string(),
        tool_call_id: tool_call_id.to_string(),
        tool_name: tool_name.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：工具完成
pub fn publish_tool_completed(
    session_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    success: bool,
    duration_ms: u64,
) {
    publish(BusEvent::ToolCompleted {
        session_id: session_id.to_string(),
        tool_call_id: tool_call_id.to_string(),
        tool_name: tool_name.to_string(),
        success,
        duration_ms,
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：文件触碰
pub fn publish_file_touched(session_id: &str, path: &str, op: FileOp) {
    publish(BusEvent::FileTouched {
        session_id: session_id.to_string(),
        path: path.to_string(),
        op,
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：会话开始
pub fn publish_session_started(session_id: &str) {
    publish(BusEvent::SessionStarted {
        session_id: session_id.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：会话结束
pub fn publish_session_ended(session_id: &str, reason: SessionEndReason) {
    publish(BusEvent::SessionEnded {
        session_id: session_id.to_string(),
        reason,
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：上下文压缩
pub fn publish_context_compacted(session_id: &str, messages_removed: usize, summary_len: usize) {
    publish(BusEvent::ContextCompacted {
        session_id: session_id.to_string(),
        messages_removed,
        summary_len,
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：使命状态变更
pub fn publish_mission_status_changed(session_id: &str, from: &str, to: &str) {
    publish(BusEvent::MissionStatusChanged {
        session_id: session_id.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：错误发生
pub fn publish_error(session_id: &str, error_type: &str, message: &str) {
    publish(BusEvent::ErrorOccurred {
        session_id: session_id.to_string(),
        error_type: error_type.to_string(),
        message: message.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

/// 便捷发布函数：自定义事件
pub fn publish_custom(session_id: &str, name: &str, payload: serde_json::Value) {
    publish(BusEvent::Custom {
        session_id: session_id.to_string(),
        name: name.to_string(),
        payload,
        timestamp: chrono::Utc::now().to_rfc3339(),
    });
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_publish_and_subscribe() {
        let mut sub = subscribe();
        // 排空可能残留的事件（并行测试干扰）
        while sub.try_recv().is_some() {}

        // 使用唯一标识便于匹配
        let marker = format!("pub_sub_test_{}", std::process::id());
        publish_tool_started(&marker, "call_1", "read_file");

        // 循环接收直到匹配到自己的事件（跳过并行测试产生的事件）
        let mut found = None;
        for _ in 0..100 {
            match sub.recv().await {
                Some(BusEvent::ToolStarted { session_id, .. }) if session_id == marker => {
                    found = Some(true);
                    break;
                }
                Some(_) => continue, // 跳过其他事件
                None => break,
            }
        }
        assert!(found.is_some(), "应收到自己发布的 ToolStarted 事件");
    }

    #[tokio::test]
    async fn test_multiple_subscribers() {
        let mut sub1 = subscribe();
        let mut sub2 = subscribe();
        // 排空残留事件
        while sub1.try_recv().is_some() {}
        while sub2.try_recv().is_some() {}

        // 使用唯一标识
        let marker = format!("multi_sub_{}", std::process::id());
        publish_file_touched(&marker, "/tmp/test.txt", FileOp::Write);

        // 两个订阅者都应收到（可能需要跳过其他事件）
        let mut found1 = false;
        let mut found2 = false;
        for _ in 0..100 {
            if !found1 {
                if let Some(BusEvent::FileTouched { session_id, .. }) = sub1.try_recv() {
                    if session_id == marker {
                        found1 = true;
                    }
                }
            }
            if !found2 {
                if let Some(BusEvent::FileTouched { session_id, .. }) = sub2.try_recv() {
                    if session_id == marker {
                        found2 = true;
                    }
                }
            }
            if found1 && found2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(found1, "订阅者1应收到事件");
        assert!(found2, "订阅者2应收到事件");
    }

    #[tokio::test]
    async fn test_no_subscriber_no_panic() {
        // 无订阅者时发布不应 panic
        publish_tool_completed("test_session", "call_1", "write_file", true, 100);
    }

    #[tokio::test]
    async fn test_try_recv_non_blocking() {
        let mut sub = subscribe();
        // 排空残留事件
        while sub.try_recv().is_some() {}

        // 队列为空时返回 None
        assert!(sub.try_recv().is_none());

        // 使用唯一标识
        let marker = format!("try_recv_{}", std::process::id());
        publish_session_started(&marker);

        // 使用 recv().await 等待事件（带超时保护）
        let mut found = false;
        for _ in 0..50 {
            match tokio::time::timeout(
                std::time::Duration::from_millis(100),
                sub.recv(),
            ).await {
                Ok(Some(BusEvent::SessionStarted { session_id, .. })) if session_id == marker => {
                    found = true;
                    break;
                }
                Ok(Some(_)) => continue, // 跳过其他事件
                Ok(None) => break,
                Err(_) => break, // 超时
            }
        }
        assert!(found, "应收到自己发布的事件");
    }

    #[tokio::test]
    async fn test_all_event_types() {
        let mut sub = subscribe();
        // 排空残留事件
        while sub.try_recv().is_some() {}

        // 使用唯一 session_id 避免并行干扰
        let sid = format!("all_events_{}", std::process::id());

        publish_tool_started(&sid, "c1", "bash");
        publish_tool_completed(&sid, "c1", "bash", true, 50);
        publish_file_touched(&sid, "/path", FileOp::Read);
        publish_file_touched(&sid, "/path2", FileOp::Edit);
        publish_file_touched(&sid, "/path3", FileOp::Delete);
        publish_session_started(&sid);
        publish_session_ended(&sid, SessionEndReason::Completed);
        publish_session_ended(&sid, SessionEndReason::Cancelled);
        publish_context_compacted(&sid, 10, 500);
        publish_mission_status_changed(&sid, "active", "paused");
        publish_error(&sid, "timeout", "推理超时");
        publish_custom(&sid, "custom_event", serde_json::json!({"key": "value"}));

        // 已知发布 12 个事件，循环接收并匹配自己的 session_id
        let mut count = 0;
        for _ in 0..200 {
            match sub.recv().await {
                Some(event) => {
                    let matches = match &event {
                        BusEvent::ToolStarted { session_id, .. } => session_id == &sid,
                        BusEvent::ToolCompleted { session_id, .. } => session_id == &sid,
                        BusEvent::FileTouched { session_id, .. } => session_id == &sid,
                        BusEvent::SessionStarted { session_id, .. } => session_id == &sid,
                        BusEvent::SessionEnded { session_id, .. } => session_id == &sid,
                        BusEvent::ContextCompacted { session_id, .. } => session_id == &sid,
                        BusEvent::MissionStatusChanged { session_id, .. } => session_id == &sid,
                        BusEvent::ErrorOccurred { session_id, .. } => session_id == &sid,
                        BusEvent::Custom { session_id, .. } => session_id == &sid,
                    };
                    if matches {
                        count += 1;
                        if count >= 12 {
                            break;
                        }
                    }
                }
                None => break,
            }
        }
        assert_eq!(count, 12, "应收到 12 个自己的事件");
    }

    #[test]
    fn test_event_serialization() {
        let event = BusEvent::ToolStarted {
            session_id: "s1".to_string(),
            tool_call_id: "c1".to_string(),
            tool_name: "bash".to_string(),
            timestamp: "2026-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("tool_started"));
        assert!(json.contains("bash"));

        let deserialized: BusEvent = serde_json::from_str(&json).unwrap();
        match deserialized {
            BusEvent::ToolStarted { tool_name, .. } => {
                assert_eq!(tool_name, "bash");
            }
            _ => panic!("反序列化类型错误"),
        }
    }

    #[tokio::test]
    async fn test_subscriber_count() {
        // 注意：并行测试共享全局 BUS，仅验证函数可用且不 panic
        let count1 = subscriber_count();
        {
            let _sub = subscribe();
            let count2 = subscriber_count();
            // 创建订阅后计数应 >= 之前
            assert!(count2 >= count1, "创建订阅后计数应增加或不变: before={}, after={}", count1, count2);
        }
        // 函数应能正常调用
        let _count3 = subscriber_count();
    }
}
