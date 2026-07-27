// =============================================================================
// CnCoder Core - 前缀哈希违背检测（借鉴 jcode `cache_tracker`）
// =============================================================================
// 当 provider 不报告 cache token 但实际有自动缓存时（如 Fireworks via
// OpenRouter、DeepSeek、Qwen、Zhipu 等），此模块通过追踪消息前缀哈希
// 来诊断 prompt cache 失效：
//
// 1. 每次请求前计算当前消息列表的前缀哈希序列
// 2. 与上次请求的前缀哈希对比
// 3. 若前缀哈希不匹配，记录 CacheViolation 并归因（已知变更 / harness bust）
//
// 与 `prompt_cache::CacheInvalidationRecord` 互补：
// - CacheInvalidationRecord：被动记录"我们知道发生了什么"的变更
// - CacheTracker：主动检测"我们不知道发生了什么"的 cache miss
// =============================================================================

use chrono::{DateTime, Utc};
use cncoder_models::types::ChatMessage;
use std::collections::VecDeque;
use std::sync::Mutex;
use tracing::{debug, info, warn};

/// 前缀哈希历史记录的最大条数
const MAX_HISTORY: usize = 10;

/// 单条消息的稳定哈希（u64，使用 FxHasher 风格的快速哈希）
///
/// 借鉴 jcode `stable_message_hash`：对 role + content + name + tool_call_id
/// 计算确定性哈希，确保相同消息始终产生相同哈希值。
fn stable_message_hash(msg: &ChatMessage) -> u64 {
    use std::hash::{Hash, Hasher};
    // 使用 std 默认 hasher（SipHash-1-3），稳定性足够且无需额外依赖
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    msg.role.hash(&mut hasher);
    // content 是 MessageContent，需要序列化后哈希以保证确定性
    msg.content.as_text().hash(&mut hasher);
    if let Some(name) = &msg.name {
        name.hash(&mut hasher);
    }
    if let Some(tool_call_id) = &msg.tool_call_id {
        tool_call_id.hash(&mut hasher);
    }
    // tool_calls 也会影响前缀稳定性
    if let Some(tool_calls) = &msg.tool_calls {
        for tc in tool_calls {
            tc.id.hash(&mut hasher);
            tc.function.name.hash(&mut hasher);
            tc.function.arguments.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 计算消息列表的前缀哈希序列
///
/// 借鉴 jcode `prefix_hashes_for_messages`：返回一个 Vec<u64>，
/// 其中第 i 个元素是前 i+1 条消息的累积哈希。
/// 这样可以精确定位前缀在哪一条消息处发生 divergence。
pub fn prefix_hashes_for_messages(messages: &[ChatMessage]) -> Vec<u64> {
    let mut hashes = Vec::with_capacity(messages.len());
    let mut accumulator: u64 = 0;
    for msg in messages {
        let msg_hash = stable_message_hash(msg);
        // 累积哈希：rotate + xor，保证顺序敏感
        accumulator = accumulator.wrapping_mul(31).wrapping_add(msg_hash);
        hashes.push(accumulator);
    }
    hashes
}

/// 前缀哈希违背记录
#[derive(Debug, Clone)]
pub struct CacheViolation {
    /// 当前 turn 编号
    pub turn: usize,
    /// 当前消息总数
    pub message_count: usize,
    /// 上次请求的前缀哈希（若存在）
    pub expected_hash: Option<u64>,
    /// 当前请求的前缀哈希
    pub actual_hash: u64,
    /// 违背原因（如 "prefix changed at message N"）
    pub reason: String,
}

/// 缓存追踪器（借鉴 jcode `CacheTracker`）
///
/// 追踪每次请求的消息前缀哈希，检测 provider prompt cache 是否被意外破坏。
/// 进程内全局单例，无需持久化（仅用于实时诊断）。
pub struct CacheTracker {
    /// 上一次请求的完整前缀哈希序列
    previous_prefix_hashes: Option<Vec<u64>>,
    /// 历史哈希记录（最近 MAX_HISTORY 条，用于调试）
    hash_history: VecDeque<u64>,
    /// 当前 turn 计数
    turn: usize,
}

impl CacheTracker {
    /// 创建新的 CacheTracker
    pub fn new() -> Self {
        Self {
            previous_prefix_hashes: None,
            hash_history: VecDeque::with_capacity(MAX_HISTORY),
            turn: 0,
        }
    }

    /// 重置追踪器（借鉴 jcode `CacheTracker::reset`）
    ///
    /// 当工具列表变化、rewind、会话切换等导致 prompt cache 必然失效时调用。
    pub fn reset(&mut self) {
        debug!("CacheTracker 已重置（prompt cache 将在下次请求重建）");
        self.previous_prefix_hashes = None;
        // 保留 hash_history 用于事后调试
    }

    /// 记录一次请求并检测前缀哈希违背
    ///
    /// 借鉴 jcode `record_request` + `record_prefix_hashes`：
    /// 1. 计算当前消息列表的前缀哈希序列
    /// 2. 与上次请求的前缀哈希对比
    /// 3. 若前缀在某个位置发生 divergence，返回 CacheViolation
    /// 4. 更新 previous_prefix_hashes 和 hash_history
    ///
    /// 返回值：
    /// - `Some(CacheViolation)`：检测到前缀哈希违背
    /// - `None`：前缀稳定（或首次请求）
    pub fn record_request(&mut self, messages: &[ChatMessage]) -> Option<CacheViolation> {
        self.turn += 1;
        let current_hashes = prefix_hashes_for_messages(messages);
        let actual_hash = current_hashes.last().copied().unwrap_or(0);

        // 更新历史记录
        if self.hash_history.len() >= MAX_HISTORY {
            self.hash_history.pop_front();
        }
        self.hash_history.push_back(actual_hash);

        let violation = if let Some(ref prev) = self.previous_prefix_hashes {
            // 对比前缀哈希序列，找到第一个 divergence 位置
            let min_len = prev.len().min(current_hashes.len());
            let diverge_at = (0..min_len).find(|&i| prev[i] != current_hashes[i]);

            if let Some(pos) = diverge_at {
                Some(CacheViolation {
                    turn: self.turn,
                    message_count: current_hashes.len(),
                    expected_hash: prev.get(pos).copied(),
                    actual_hash: current_hashes[pos],
                    reason: format!(
                        "前缀哈希在第 {} 条消息处发生 divergence（cache miss 预期）",
                        pos + 1
                    ),
                })
            } else if current_hashes.len() < prev.len() {
                // 前缀变短（如 rewind/compaction），不算违背但需要重置
                debug!(
                    "前缀哈希序列变短（{} -> {}），可能是 rewind/compaction",
                    prev.len(),
                    current_hashes.len()
                );
                None
            } else {
                // 前缀稳定，cache 应该命中
                debug!(
                    "前缀哈希稳定（{} 条消息），cache 应该命中",
                    current_hashes.len()
                );
                None
            }
        } else {
            // 首次请求，无对比基准
            debug!("首次请求，记录前缀哈希（{} 条消息）", current_hashes.len());
            None
        };

        self.previous_prefix_hashes = Some(current_hashes);
        violation
    }

    /// 获取当前 turn 编号
    pub fn turn(&self) -> usize {
        self.turn
    }

    /// 获取历史哈希记录（用于调试）
    pub fn hash_history(&self) -> &VecDeque<u64> {
        &self.hash_history
    }
}

impl Default for CacheTracker {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 进程级全局 CacheTracker（用于 agent.rs 等无法直接持有状态的场景）
// =============================================================================

static GLOBAL_TRACKER: Mutex<Option<CacheTracker>> = Mutex::new(None);

/// 上一次请求时间（用于归因时确定时间窗口起点）
///
/// 借鉴 jcode：检测到违背时，只查询自上次请求以来的失效记录，
/// 避免使用过期的归因信息（如 1 小时前的 LRU 淘汰不应解释当前的 cache miss）。
static LAST_REQUEST_TIME: Mutex<Option<DateTime<Utc>>> = Mutex::new(None);

/// 默认归因时间窗口（当无上次请求时间时回退使用）
const DEFAULT_ATTRIBUTION_WINDOW_SECS: i64 = 3600; // 1 小时

/// 初始化全局 CacheTracker
pub fn init_global_tracker() {
    // R15-DEEP-035: 与本仓库其他模块（provider_health.rs、event_bus.rs 等）统一约定，
    // Mutex 中毒后必须恢复并记录一次性错误日志，便于排查底层 panic 原因。
    // 原实现 `if let Ok(guard) = ...lock()` 在 Mutex 中毒时静默失败，
    // 导致 CacheTracker 永远无法初始化，prompt-cache 违背检测功能悄无声息地失效。
    let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
        static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "CacheTracker GLOBAL_TRACKER Mutex 中毒（持锁期间发生 panic），已恢复使用内部数据"
            );
        });
        e.into_inner()
    });
    if guard.is_none() {
        *guard = Some(CacheTracker::new());
        debug!("全局 CacheTracker 已初始化");
    }
}

/// 重置全局 CacheTracker
pub fn reset_global_tracker() {
    // R15-DEEP-035: 同 init_global_tracker，Mutex 中毒需恢复并记录日志
    let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
        static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "CacheTracker GLOBAL_TRACKER Mutex 中毒（reset_global_tracker 路径），已恢复"
            );
        });
        e.into_inner()
    });
    if let Some(tracker) = guard.as_mut() {
        tracker.reset();
    }
}

/// 记录一次请求并检测前缀哈希违背（使用全局 CacheTracker）
///
/// 借鉴 jcode `record_request` + 归因联动：
/// 1. 调用 `CacheTracker::record_request` 检测前缀哈希违背
/// 2. 若检测到违背，自动查询自上次请求以来的 `CacheInvalidationRecord`
/// 3. 调用 `attribute_violation_with_time_window` 进行归因
/// 4. 在日志中同时记录原始违背原因和归因结果
///
/// 返回 CacheViolation 的 reason 字符串（若检测到违背）。
/// 归因结果通过日志输出，不修改返回值以保持向后兼容。
pub fn record_global_request(messages: &[ChatMessage]) -> Option<String> {
    let now = Utc::now();
    // 读取上次请求时间（用于归因时间窗口）
    // R15-DEEP-035: LAST_REQUEST_TIME 同样需要恢复中毒 Mutex
    let last_request_time = LAST_REQUEST_TIME
        .lock()
        .unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker LAST_REQUEST_TIME Mutex 中毒（record_global_request 读取路径），已恢复"
                );
            });
            e.into_inner()
        })
        .as_ref()
        .copied();

    let result = {
        let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker GLOBAL_TRACKER Mutex 中毒（record_global_request 路径），已恢复"
                );
            });
            e.into_inner()
        });
        if let Some(tracker) = guard.as_mut() {
            tracker.record_request(messages).map(|v| {
                // 集成归因逻辑：使用上次请求时间作为时间窗口起点
                let window_start = last_request_time.unwrap_or_else(|| {
                    now - chrono::Duration::seconds(DEFAULT_ATTRIBUTION_WINDOW_SECS)
                });
                let attributed = attribute_violation_with_time_window(&v.reason, window_start);
                warn!(
                    "Cache 违背检测: turn={}, messages={}, reason={}\n归因: {}",
                    v.turn, v.message_count, v.reason, attributed
                );
                v.reason
            })
        } else {
            None
        }
    };

    // 更新 last_request_time（无论是否检测到违背）
    {
        let mut t = LAST_REQUEST_TIME.lock().unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker LAST_REQUEST_TIME Mutex 中毒（record_global_request 写入路径），已恢复"
                );
            });
            e.into_inner()
        });
        *t = Some(now);
    }

    result
}

/// 检查最近是否有已知的 cache 失效记录可以解释当前违背
///
/// 借鉴 jcode 的"归因"机制：若有 CacheInvalidationRecord 能解释这次违背，
/// 则归因为已知变更（非 bug）；否则报警"harness bust"。
pub fn attribute_violation(
    violation_reason: &str,
    invalidations: &[crate::prompt_cache::CacheInvalidationRecord],
) -> String {
    if invalidations.is_empty() {
        return format!(
            "harness bust 警告：检测到 cache 违背（{}），但无已知失效记录可解释。\
             可能是消息序列被意外修改。",
            violation_reason
        );
    }

    let sources: Vec<&str> = invalidations.iter().map(|r| r.source.as_str()).collect();
    info!(
        "Cache 违背已归因（{}），失效来源: {:?}",
        violation_reason, sources
    );
    format!(
        "已知变更导致的 cache miss（{}），失效来源: {:?}。\
         这是预期行为，无需担心。",
        violation_reason, sources
    )
}

/// 带时间窗口的归因（借鉴 jcode `attribute_with_window`）
///
/// 从 `since` 到当前时刻的失效记录会被考虑，避免使用过期归因。
/// 适用于 `record_global_request` 自动归因场景：使用上次请求时间作为窗口起点。
pub fn attribute_violation_with_time_window(
    violation_reason: &str,
    since: DateTime<Utc>,
) -> String {
    let invalidations = crate::prompt_cache::cache_invalidation_since(since);
    if invalidations.is_empty() {
        debug!(
            "归因查询窗口 [{} .. 现在] 内无失效记录，触发 harness bust 警告",
            since.to_rfc3339()
        );
    } else {
        debug!(
            "归因查询窗口 [{} .. 现在] 内找到 {} 条失效记录",
            since.to_rfc3339(),
            invalidations.len()
        );
    }
    attribute_violation(violation_reason, &invalidations)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_message_hash_is_deterministic() {
        let msg = ChatMessage::system("测试消息");
        let hash1 = stable_message_hash(&msg);
        let hash2 = stable_message_hash(&msg);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn stable_message_hash_differs_for_different_content() {
        let msg1 = ChatMessage::system("内容A");
        let msg2 = ChatMessage::system("内容B");
        assert_ne!(stable_message_hash(&msg1), stable_message_hash(&msg2));
    }

    #[test]
    fn stable_message_hash_differs_for_different_roles() {
        let msg1 = ChatMessage::system("相同内容");
        let msg2 = ChatMessage::user("相同内容");
        assert_ne!(stable_message_hash(&msg1), stable_message_hash(&msg2));
    }

    #[test]
    fn prefix_hashes_are_order_sensitive() {
        let msgs1 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("用户"),
        ];
        let msgs2 = vec![
            ChatMessage::user("用户"),
            ChatMessage::system("系统"),
        ];
        let hashes1 = prefix_hashes_for_messages(&msgs1);
        let hashes2 = prefix_hashes_for_messages(&msgs2);
        assert_ne!(hashes1, hashes2);
    }

    #[test]
    fn prefix_hashes_accumulate() {
        let msgs = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("用户"),
        ];
        let hashes = prefix_hashes_for_messages(&msgs);
        assert_eq!(hashes.len(), 2);
        // 第二个哈希应该包含第一个的信息（累积）
        assert_ne!(hashes[0], hashes[1]);
    }

    #[test]
    fn cache_tracker_detects_violation_on_content_change() {
        let mut tracker = CacheTracker::new();

        // 首次请求
        let msgs1 = vec![ChatMessage::system("系统指令")];
        assert!(tracker.record_request(&msgs1).is_none());

        // 第二次请求，系统指令变化 → 应检测到违背
        let msgs2 = vec![ChatMessage::system("修改后的系统指令")];
        let violation = tracker.record_request(&msgs2);
        assert!(violation.is_some());
        assert_eq!(violation.unwrap().turn, 2);
    }

    #[test]
    fn cache_tracker_no_violation_on_append() {
        let mut tracker = CacheTracker::new();

        // 首次请求：2 条消息
        let msgs1 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("问题1"),
        ];
        assert!(tracker.record_request(&msgs1).is_none());

        // 第二次请求：追加一条消息（前缀不变）→ 无违背
        let msgs2 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
        ];
        assert!(tracker.record_request(&msgs2).is_none());
    }

    #[test]
    fn cache_tracker_detects_violation_on_middle_change() {
        let mut tracker = CacheTracker::new();

        let msgs1 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
        ];
        assert!(tracker.record_request(&msgs1).is_none());

        // 中间消息变化 → 应检测到违背
        let msgs2 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("修改后的问题"),
            ChatMessage::assistant("回答1"),
        ];
        let violation = tracker.record_request(&msgs2);
        assert!(violation.is_some());
        let v = violation.unwrap();
        assert_eq!(v.turn, 2);
        assert!(v.reason.contains("divergence"));
    }

    #[test]
    fn cache_tracker_reset_clears_previous() {
        let mut tracker = CacheTracker::new();

        let msgs1 = vec![ChatMessage::system("系统")];
        tracker.record_request(&msgs1);

        tracker.reset();

        // 重置后，新请求不应检测到违背（无对比基准）
        let msgs2 = vec![ChatMessage::system("新系统")];
        assert!(tracker.record_request(&msgs2).is_none());
    }

    #[test]
    fn cache_tracker_handles_empty_messages() {
        let mut tracker = CacheTracker::new();
        let msgs: Vec<ChatMessage> = vec![];
        assert!(tracker.record_request(&msgs).is_none());
    }

    #[test]
    fn cache_tracker_history_capped() {
        let mut tracker = CacheTracker::new();
        // 记录超过 MAX_HISTORY 次请求
        for i in 0..(MAX_HISTORY + 5) {
            let msgs = vec![ChatMessage::system(format!("系统 {}", i))];
            tracker.record_request(&msgs);
        }
        assert!(tracker.hash_history().len() <= MAX_HISTORY);
    }

    #[test]
    fn attribute_violation_with_known_invalidation() {
        use chrono::Utc;
        let invalidations = vec![crate::prompt_cache::CacheInvalidationRecord {
            source: "config_reload".to_string(),
            detail: "配置热重载".to_string(),
            timestamp: Utc::now(),
        }];
        let result = attribute_violation("前缀哈希 divergence", &invalidations);
        assert!(result.contains("已知变更"));
    }

    #[test]
    fn attribute_violation_without_invalidation() {
        let result = attribute_violation("前缀哈希 divergence", &[]);
        assert!(result.contains("harness bust"));
    }

    #[test]
    fn attribute_violation_with_time_window_filters_old_records() {
        use chrono::{Duration, Utc};
        // 记录一条失效（source=window_test_old）
        crate::prompt_cache::record_cache_invalidation("window_test_old", "旧记录");
        // 等待时间窗口之外：使用未来的时间作为窗口起点
        let future = Utc::now() + Duration::seconds(60);
        let result = attribute_violation_with_time_window("测试违背", future);
        // 时间窗口在未来，应过滤掉所有记录 → harness bust
        assert!(
            result.contains("harness bust"),
            "未来窗口应过滤掉所有记录，实际: {}",
            result
        );
    }

    #[test]
    fn attribute_violation_with_time_window_includes_recent_records() {
        // 记录一条失效（source=window_test_recent）
        crate::prompt_cache::record_cache_invalidation("window_test_recent", "新记录");
        // 使用 1 小时前作为窗口起点，应包含刚才记录的失效
        let window_start = Utc::now() - chrono::Duration::seconds(DEFAULT_ATTRIBUTION_WINDOW_SECS);
        let result = attribute_violation_with_time_window("测试违背", window_start);
        assert!(
            result.contains("已知变更"),
            "1 小时窗口应包含刚才记录的失效，实际: {}",
            result
        );
        assert!(
            result.contains("window_test_recent"),
            "归因结果应包含失效来源，实际: {}",
            result
        );
    }

    #[test]
    fn record_global_request_updates_last_request_time_and_attributes() {
        init_global_tracker();
        reset_global_tracker();

        // 首次请求：无违背
        let msgs1 = vec![ChatMessage::system("首次系统指令")];
        assert!(record_global_request(&msgs1).is_none());

        // 记录一条失效（模拟系统指令变更）
        crate::prompt_cache::record_cache_invalidation(
            "test_record_global",
            "测试 record_global_request 归因",
        );

        // 第二次请求：系统指令变更 → 应检测到违背并自动归因
        let msgs2 = vec![ChatMessage::system("修改后系统指令")];
        let violation = record_global_request(&msgs2);
        assert!(violation.is_some(), "系统指令变更应触发违背");

        reset_global_tracker();
    }

    #[test]
    fn global_tracker_basic_flow() {
        init_global_tracker();
        let msgs = vec![ChatMessage::system("全局测试")];
        // 首次请求不应返回违背
        assert!(record_global_request(&msgs).is_none());
        reset_global_tracker();
    }
}
