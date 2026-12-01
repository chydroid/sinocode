// =============================================================================
// SinoCode Core - 结构化压缩事件追踪 (Compaction Event Tracking)
// =============================================================================
// CompactionEvent 和 CompactionStats：
// - 将每次压缩作为结构化事件记录，包含完整的压缩指标
// - 支持触发原因、耗时、丢弃消息数、压缩后消息数等关键指标
// - 提供压缩统计快照，用于可观测性和性能分析
//
// 与现有 CompactionResult 的关系：
//   - CompactionResult：压缩操作的返回值，包含 tokens_before/after 等基本指标
//   - CompactionEvent：独立的事件追踪结构体，记录更完整的上下文信息
//   - 两者互补：CompactionResult 用于流程控制，CompactionEvent 用于可观测性
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tracing::debug;

/// 压缩触发原因
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// 上下文达到阈值自动触发
    ContextLimit,
    /// 用户手动触发
    Manual,
    /// 自动压缩（基于 token 估算）
    Auto,
    /// 请求体过大（413 错误）
    PayloadTooLarge,
    /// 流式响应中的上下文超限错误
    StreamContextLimit,
    /// 强制压缩（多次重试后）
    Forced,
}

impl std::fmt::Display for CompactionTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompactionTrigger::ContextLimit => write!(f, "context_limit"),
            CompactionTrigger::Manual => write!(f, "manual"),
            CompactionTrigger::Auto => write!(f, "auto"),
            CompactionTrigger::PayloadTooLarge => write!(f, "payload_too_large"),
            CompactionTrigger::StreamContextLimit => write!(f, "stream_context_limit"),
            CompactionTrigger::Forced => write!(f, "forced"),
        }
    }
}

/// 结构化压缩事件
///
/// 记录每次压缩的完整指标，用于可观测性和性能分析。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionEvent {
    /// 触发原因
    pub trigger: CompactionTrigger,
    /// 压缩前 token 数（估算）
    pub pre_tokens: Option<u64>,
    /// 压缩后 token 数（估算）
    pub post_tokens: Option<u64>,
    /// 节省的 token 数
    pub tokens_saved: Option<u64>,
    /// 压缩耗时（毫秒）
    pub duration_ms: Option<u64>,
    /// 丢弃的消息数（完全移除，不进入摘要）
    pub messages_dropped: Option<usize>,
    /// 压缩的消息数（进入摘要）
    pub messages_compacted: Option<usize>,
    /// 摘要字符数
    pub summary_chars: Option<usize>,
    /// 压缩后剩余的活跃消息数
    pub active_messages: Option<usize>,
    /// 事件时间戳
    pub timestamp: chrono::DateTime<chrono::Utc>,

    // ── P2（v1.0.618）：摘要事件可审计字段（对标 DSH compaction/summary 事件）──
    /// LLM 摘要请求的真实 usage（prompt/completion/total），规则式压缩为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CompactionUsage>,
    /// 摘要请求是否走了 LLM 流式调用（true）或规则式（false / None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_llm_stream: Option<bool>,
    /// 摘要模型名（provider/model 形态，P1 摘要路由后可能不同于主模型）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summarization_model: Option<String>,
}

/// P2（v1.0.618）：压缩摘要请求的 usage 快照（对标 DSH `compaction/summary.usage`）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CompactionUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

impl CompactionEvent {
    /// 创建新的压缩事件
    pub fn new(trigger: CompactionTrigger) -> Self {
        Self {
            trigger,
            pre_tokens: None,
            post_tokens: None,
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: None,
            messages_compacted: None,
            summary_chars: None,
            active_messages: None,
            timestamp: chrono::Utc::now(),
            usage: None,
            is_llm_stream: None,
            summarization_model: None,
        }
    }

    /// 计算压缩率（0.0-1.0，越高表示压缩效果越好）
    pub fn compression_ratio(&self) -> Option<f64> {
        match (self.pre_tokens, self.post_tokens) {
            (Some(pre), Some(post)) if pre > 0 => Some(1.0 - (post as f64 / pre as f64)),
            _ => None,
        }
    }

    /// P2：从 `sinocode_models::types::Usage` 构造 `CompactionUsage`。
    pub fn usage_from_model_usage(u: &sinocode_models::types::Usage) -> CompactionUsage {
        CompactionUsage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            total_tokens: u.total_tokens,
        }
    }
}

/// 压缩统计快照
///
/// 提供当前会话的压缩统计概览。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CompactionStats {
    /// 总压缩次数
    pub total_compactions: usize,
    /// 当前活跃消息数
    pub active_messages: usize,
    /// 是否有摘要
    pub has_summary: bool,
    /// 累计节省的 token 数
    pub total_tokens_saved: u64,
    /// 累计压缩耗时（毫秒）
    pub total_duration_ms: u64,
    /// 累计丢弃的消息数
    pub total_messages_dropped: usize,
    /// 最近一次压缩事件
    pub last_compaction: Option<CompactionEvent>,
}

/// 压缩事件追踪器（聚合）
///
/// 记录会话级别的压缩历史，提供统计聚合。
/// 使用 Mutex 保护，线程安全。
pub struct CompactionEventTracker {
    /// 压缩事件历史（最多保留 MAX_HISTORY 条）
    events: Mutex<Vec<CompactionEvent>>,
    /// 最大历史记录数
    max_history: usize,
}

/// 最大保留的压缩事件历史数
const DEFAULT_MAX_HISTORY: usize = 50;

impl CompactionEventTracker {
    /// 创建新的追踪器
    pub fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            max_history: DEFAULT_MAX_HISTORY,
        }
    }

    /// 创建带自定义最大历史数的追踪器
    pub fn with_max_history(max_history: usize) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            max_history,
        }
    }

    /// 记录一次压缩事件
    pub fn record(&self, event: CompactionEvent) {
        // CONC-BUG-009 修复：Mutex 中毒恢复，避免压缩流程 panic 级联扩散
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());

        // 记录压缩指标
        if let Some(saved) = event.tokens_saved {
            debug!(
                "CompactionEvent: trigger={}, tokens_saved={}, duration_ms={:?}, ratio={:?}",
                event.trigger,
                saved,
                event.duration_ms,
                event.compression_ratio()
            );
        }

        events.push(event);

        // 超过最大历史数时，移除最旧的记录
        if events.len() > self.max_history {
            events.remove(0);
        }
    }

    /// 获取压缩统计快照
    pub fn stats(&self) -> CompactionStats {
        let events = self.events.lock().unwrap_or_else(|e| e.into_inner());

        let total_compactions = events.len();
        let total_tokens_saved: u64 = events.iter().filter_map(|e| e.tokens_saved).sum();
        let total_duration_ms: u64 = events.iter().filter_map(|e| e.duration_ms).sum();
        let total_messages_dropped: usize = events.iter().filter_map(|e| e.messages_dropped).sum();
        let last_compaction = events.last().cloned();

        CompactionStats {
            total_compactions,
            active_messages: last_compaction
                .as_ref()
                .and_then(|e| e.active_messages)
                .unwrap_or(0),
            has_summary: last_compaction
                .as_ref()
                .and_then(|e| e.summary_chars)
                .map(|c| c > 0)
                .unwrap_or(false),
            total_tokens_saved,
            total_duration_ms,
            total_messages_dropped,
            last_compaction,
        }
    }

    /// 获取所有压缩事件历史
    pub fn history(&self) -> Vec<CompactionEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 清空历史
    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl Default for CompactionEventTracker {
    fn default() -> Self {
        Self::new()
    }
}

// -------------------- 进程级全局追踪器（便于从 ContextManager 集成） --------------------

use std::sync::OnceLock;

/// 进程级全局追踪器（按 session_id 隔离）
///
/// 提供全局入口，避免修改 ContextManager 的构造签名。
/// ContextManager 在 compact/compact_pipeline 末尾调用 `record_global`。
static GLOBAL_TRACKERS: OnceLock<Mutex<std::collections::HashMap<String, CompactionEventTracker>>> =
    OnceLock::new();

fn global_trackers() -> &'static Mutex<std::collections::HashMap<String, CompactionEventTracker>> {
    GLOBAL_TRACKERS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// 记录一次压缩事件到全局追踪器（按 session_id 隔离）
///
/// 若 session_id 为空，使用 "__default__"。
pub fn record_global(session_id: &str, event: CompactionEvent) {
    let sid = if session_id.is_empty() {
        "__default__"
    } else {
        session_id
    };
    let mut trackers = global_trackers().lock().unwrap_or_else(|e| e.into_inner());
    let tracker = trackers.entry(sid.to_string()).or_default();
    tracker.record(event);
}

/// 获取指定会话的压缩统计快照
pub fn stats_for(session_id: &str) -> Option<CompactionStats> {
    let trackers = global_trackers().lock().unwrap_or_else(|e| e.into_inner());
    trackers.get(session_id).map(|t| t.stats())
}

/// 获取指定会话的压缩事件历史
pub fn history_for(session_id: &str) -> Vec<CompactionEvent> {
    let trackers = global_trackers().lock().unwrap_or_else(|e| e.into_inner());
    trackers
        .get(session_id)
        .map(|t| t.history())
        .unwrap_or_default()
}

/// 清除指定会话的压缩事件历史
pub fn forget(session_id: &str) {
    let mut trackers = global_trackers().lock().unwrap_or_else(|e| e.into_inner());
    trackers.remove(session_id);
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compaction_event_creation() {
        let event = CompactionEvent::new(CompactionTrigger::Auto);
        assert_eq!(event.trigger, CompactionTrigger::Auto);
        assert!(event.pre_tokens.is_none());
        assert!(event.post_tokens.is_none());
    }

    #[test]
    fn test_compression_ratio() {
        let mut event = CompactionEvent::new(CompactionTrigger::ContextLimit);
        event.pre_tokens = Some(10000);
        event.post_tokens = Some(3000);
        event.tokens_saved = Some(7000);

        let ratio = event.compression_ratio().unwrap();
        assert!((ratio - 0.7).abs() < 0.001); // 70% 压缩率
    }

    #[test]
    fn test_compression_ratio_no_data() {
        let event = CompactionEvent::new(CompactionTrigger::Manual);
        assert!(event.compression_ratio().is_none());
    }

    #[test]
    fn test_compression_ratio_zero_pre() {
        let mut event = CompactionEvent::new(CompactionTrigger::Forced);
        event.pre_tokens = Some(0);
        event.post_tokens = Some(0);
        assert!(event.compression_ratio().is_none());
    }

    #[test]
    fn test_tracker_record_and_stats() {
        let tracker = CompactionEventTracker::new();

        let mut event1 = CompactionEvent::new(CompactionTrigger::Auto);
        event1.pre_tokens = Some(10000);
        event1.post_tokens = Some(4000);
        event1.tokens_saved = Some(6000);
        event1.duration_ms = Some(1500);
        event1.messages_dropped = Some(5);
        event1.active_messages = Some(20);

        let mut event2 = CompactionEvent::new(CompactionTrigger::ContextLimit);
        event2.pre_tokens = Some(8000);
        event2.post_tokens = Some(3000);
        event2.tokens_saved = Some(5000);
        event2.duration_ms = Some(2000);
        event2.messages_dropped = Some(3);
        event2.active_messages = Some(15);

        tracker.record(event1);
        tracker.record(event2);

        let stats = tracker.stats();
        assert_eq!(stats.total_compactions, 2);
        assert_eq!(stats.total_tokens_saved, 11000);
        assert_eq!(stats.total_duration_ms, 3500);
        assert_eq!(stats.total_messages_dropped, 8);
        assert_eq!(stats.active_messages, 15);
        assert!(stats.last_compaction.is_some());
    }

    #[test]
    fn test_tracker_max_history() {
        let tracker = CompactionEventTracker::with_max_history(3);

        for _ in 0..5 {
            let event = CompactionEvent::new(CompactionTrigger::Auto);
            tracker.record(event);
        }

        let history = tracker.history();
        assert_eq!(history.len(), 3); // 只保留最近 3 条
    }

    #[test]
    fn test_tracker_clear() {
        let tracker = CompactionEventTracker::new();
        tracker.record(CompactionEvent::new(CompactionTrigger::Manual));
        assert_eq!(tracker.stats().total_compactions, 1);

        tracker.clear();
        assert_eq!(tracker.stats().total_compactions, 0);
    }

    #[test]
    fn test_trigger_display() {
        assert_eq!(CompactionTrigger::ContextLimit.to_string(), "context_limit");
        assert_eq!(CompactionTrigger::Manual.to_string(), "manual");
        assert_eq!(
            CompactionTrigger::PayloadTooLarge.to_string(),
            "payload_too_large"
        );
        assert_eq!(CompactionTrigger::Forced.to_string(), "forced");
    }

    #[test]
    fn test_stats_empty_tracker() {
        let tracker = CompactionEventTracker::new();
        let stats = tracker.stats();
        assert_eq!(stats.total_compactions, 0);
        assert_eq!(stats.total_tokens_saved, 0);
        assert!(stats.last_compaction.is_none());
    }

    #[test]
    fn test_event_with_summary() {
        let mut event = CompactionEvent::new(CompactionTrigger::Auto);
        event.summary_chars = Some(500);
        event.active_messages = Some(10);

        let tracker = CompactionEventTracker::new();
        tracker.record(event);

        let stats = tracker.stats();
        assert!(stats.has_summary);
        assert_eq!(stats.active_messages, 10);
    }
}
