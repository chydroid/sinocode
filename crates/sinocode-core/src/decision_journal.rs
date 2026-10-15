// =============================================================================
// SinoCode Core - 决策日志 (Decision Journal)
// =============================================================================
// 借鉴 jcode `decision_journal`：
// - 结构化记录 agent 每步推理决策的原因
// - 持久化到会话日志，支持事后回溯"为什么选这个工具/为什么停止/为什么重试"
// - 进程级内存缓冲 + 写入 session_log 持久化
// - 解决 StepClassification 仅运行时使用、未持久化的问题
//
// 解决的问题：
//   现有 StepClassification（Final/Continue/ThinkOnly/Invalid 等）仅用于运行时分支决策，
//   事后无法回溯"为什么判定为 ThinkOnly"。
//   调试复杂 agent 行为时，缺少决策链路的可观测性。
//   本模块提供结构化决策记录，支持调试和审计。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;
use tracing::debug;

/// 决策类型（对应 StepClassification 但可序列化）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionType {
    /// 正常完成
    Final,
    /// 继续循环（有工具调用）
    Continue,
    /// 文本工具调用
    TextToolCall,
    /// 仅思考
    ThinkOnly,
    /// 无效/空响应
    Invalid,
    /// 内容被过滤
    Filtered,
    /// 模型错误
    Failed,
    /// 上下文超限重试
    ContextLimitRetry,
    /// 截断自动续写
    AutoContinue,
    /// 流式规则触发
    RuleTriggered,
    /// 工具失败重试
    ToolFailureRetry,
    /// 用户取消
    Cancelled,
    /// 迭代上限达到
    MaxIterationsReached,
}

/// 决策原因详情
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionReason {
    /// 触发决策的关键字段（如 finish_reason="stop"）
    pub trigger: String,
    /// 人类可读的原因描述
    pub description: String,
    /// 关联的上下文数据（如 tool_count、content_len 等）
    pub context: HashMap<String, String>,
}

/// 单条决策记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionEntry {
    /// 决策序号（同一会话内递增）
    pub seq: u64,
    /// 决策类型
    pub decision: DecisionType,
    /// 决策原因
    pub reason: DecisionReason,
    /// 当前迭代轮次
    pub iteration: usize,
    /// 时间戳（RFC3339）
    pub timestamp: String,
    /// 距会话开始的毫秒数
    pub elapsed_ms: u64,
}

/// 会话级决策日志
#[derive(Debug, Default)]
struct SessionJournal {
    /// 决策记录
    entries: Vec<DecisionEntry>,
    /// 下一个序号
    next_seq: u64,
    /// 会话开始时间
    start: Option<Instant>,
}

/// 进程级全局注册表：session_id -> SessionJournal
static REGISTRY: Mutex<Option<HashMap<String, SessionJournal>>> = Mutex::new(None);

/// CONC-BUG-005 修复：Mutex 中毒恢复。原代码使用 `expect("poisoned")` 在任意线程
/// panic 持锁后会导致后续所有调用级联 panic。改为 `into_inner()` 取出内部数据继续使用，
/// 避免 panic 扩散。其他模块（checkpoint.rs、session_store_sqlite.rs）已采用此策略。
fn lock_registry() -> std::sync::MutexGuard<'static, Option<HashMap<String, SessionJournal>>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn ensure_init() {
    let mut reg = lock_registry();
    if reg.is_none() {
        *reg = Some(HashMap::new());
    }
}

/// 初始化会话的决策日志（在会话开始时调用）
pub fn init_session(session_id: &str) {
    ensure_init();
    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    reg.insert(
        session_id.to_string(),
        SessionJournal {
            entries: Vec::new(),
            next_seq: 1,
            start: Some(Instant::now()),
        },
    );
    debug!("DecisionJournal: 已初始化会话 {}", session_id);
}

/// 记录一条决策
///
/// # 参数
/// - `session_id`: 会话 ID
/// - `decision`: 决策类型
/// - `trigger`: 触发字段（如 "finish_reason=stop"）
/// - `description`: 人类可读的原因
/// - `iteration`: 当前迭代轮次
pub fn record(
    session_id: &str,
    decision: DecisionType,
    trigger: impl Into<String>,
    description: impl Into<String>,
    iteration: usize,
) {
    record_with_context(
        session_id,
        decision,
        trigger,
        description,
        iteration,
        HashMap::new(),
    );
}

/// 记录一条决策（带上下文）
pub fn record_with_context(
    session_id: &str,
    decision: DecisionType,
    trigger: impl Into<String>,
    description: impl Into<String>,
    iteration: usize,
    context: HashMap<String, String>,
) {
    ensure_init();
    let now = Instant::now();

    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    let journal = reg
        .entry(session_id.to_string())
        .or_insert_with(|| SessionJournal {
            entries: Vec::new(),
            next_seq: 1,
            start: Some(now),
        });

    let elapsed_ms = journal
        .start
        .map(|s| now.duration_since(s).as_millis() as u64)
        .unwrap_or(0);

    let entry = DecisionEntry {
        seq: journal.next_seq,
        decision,
        reason: DecisionReason {
            trigger: trigger.into(),
            description: description.into(),
            context,
        },
        iteration,
        timestamp: chrono::Utc::now().to_rfc3339(),
        elapsed_ms,
    };

    debug!(
        "DecisionJournal[{}]: #{} {:?} - {}",
        session_id, entry.seq, entry.decision, entry.reason.description
    );

    journal.entries.push(entry);
    journal.next_seq += 1;

    // 限制内存中保留的条数（防止长会话内存膨胀）
    const MAX_ENTRIES: usize = 500;
    if journal.entries.len() > MAX_ENTRIES {
        let excess = journal.entries.len() - MAX_ENTRIES;
        journal.entries.drain(0..excess);
    }
}

/// 获取会话的所有决策记录（用于持久化到 session_log）
pub fn get_entries(session_id: &str) -> Vec<DecisionEntry> {
    ensure_init();
    let reg = lock_registry();
    let reg = reg.as_ref().unwrap();

    match reg.get(session_id) {
        Some(journal) => journal.entries.clone(),
        None => Vec::new(),
    }
}

/// 获取决策记录数
pub fn entry_count(session_id: &str) -> usize {
    ensure_init();
    let reg = lock_registry();
    let reg = reg.as_ref().unwrap();

    reg.get(session_id).map(|j| j.entries.len()).unwrap_or(0)
}

/// 按决策类型统计
pub fn stats_by_type(session_id: &str) -> HashMap<String, u64> {
    ensure_init();
    let reg = lock_registry();
    let reg = reg.as_ref().unwrap();

    let mut stats: HashMap<String, u64> = HashMap::new();
    if let Some(journal) = reg.get(session_id) {
        for entry in &journal.entries {
            let key = format!("{:?}", entry.decision);
            *stats.entry(key).or_insert(0) += 1;
        }
    }
    stats
}

/// 清理会话决策日志（会话结束时调用，防止内存泄漏）
pub fn forget(session_id: &str) {
    ensure_init();
    let mut reg = lock_registry();
    if let Some(reg) = reg.as_mut() {
        if reg.remove(session_id).is_some() {
            debug!("DecisionJournal: 已清理会话 {}", session_id);
        }
    }
}

/// 列出所有已知会话 ID（R10-DEEP-014 修复）
///
/// 返回所有当前在内存注册表中有决策日志的 session_id 列表。
/// 用于 /progress 等命令在没有显式 session_id 参数时，
/// 枚举最近活跃会话的决策状态，避免读取 API 完全闲置。
pub fn all_sessions() -> Vec<String> {
    ensure_init();
    let reg = lock_registry();
    match reg.as_ref() {
        Some(reg) => reg.keys().cloned().collect(),
        None => Vec::new(),
    }
}

/// 生成决策摘要报告（用于调试输出）
pub fn summary_report(session_id: &str) -> String {
    ensure_init();
    let reg = lock_registry();
    let reg = reg.as_ref().unwrap();

    match reg.get(session_id) {
        None => "决策日志未初始化".to_string(),
        Some(journal) => {
            let mut output = String::new();
            output.push_str(&format!(
                "=== 决策日志摘要（共 {} 条）===\n",
                journal.entries.len()
            ));

            // 直接在此处计算 stats，避免调用 stats_by_type（会再次获取同一把锁导致死锁）
            let mut stats: HashMap<String, u64> = HashMap::new();
            for entry in &journal.entries {
                let key = format!("{:?}", entry.decision);
                *stats.entry(key).or_insert(0) += 1;
            }
            output.push_str("按类型统计:\n");
            for (dtype, count) in &stats {
                output.push_str(&format!("  {:30} {} 次\n", dtype, count));
            }

            // 最后 10 条决策
            let recent: Vec<&DecisionEntry> = journal.entries.iter().rev().take(10).collect();
            output.push_str("\n最近 10 条决策:\n");
            for entry in recent.iter().rev() {
                output.push_str(&format!(
                    "  #{} [iter={}] {:?} - {}\n",
                    entry.seq, entry.iteration, entry.decision, entry.reason.description
                ));
            }

            output
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn cleanup(sid: &str) {
        forget(sid);
    }

    #[test]
    fn test_init_session() {
        let sid = "test_dj_init";
        cleanup(sid);

        init_session(sid);
        assert_eq!(entry_count(sid), 0);
        cleanup(sid);
    }

    #[test]
    fn test_record_basic() {
        let sid = "test_dj_record";
        cleanup(sid);

        init_session(sid);
        record(
            sid,
            DecisionType::Final,
            "finish_reason=stop",
            "模型正常完成回复",
            1,
        );

        assert_eq!(entry_count(sid), 1);

        let entries = get_entries(sid);
        assert_eq!(entries[0].seq, 1);
        assert_eq!(entries[0].decision, DecisionType::Final);
        assert_eq!(entries[0].iteration, 1);
        assert_eq!(entries[0].reason.trigger, "finish_reason=stop");
        cleanup(sid);
    }

    #[test]
    fn test_record_multiple() {
        let sid = "test_dj_multiple";
        cleanup(sid);

        init_session(sid);
        record(sid, DecisionType::Continue, "has_tool_calls", "执行工具", 1);
        record(sid, DecisionType::Continue, "has_tool_calls", "执行工具", 2);
        record(sid, DecisionType::Final, "finish_reason=stop", "完成", 3);

        assert_eq!(entry_count(sid), 3);

        let entries = get_entries(sid);
        assert_eq!(entries[0].seq, 1);
        assert_eq!(entries[1].seq, 2);
        assert_eq!(entries[2].seq, 3);
        cleanup(sid);
    }

    #[test]
    fn test_record_with_context() {
        let sid = "test_dj_context";
        cleanup(sid);

        init_session(sid);
        let mut ctx = HashMap::new();
        ctx.insert("tool_count".to_string(), "3".to_string());
        ctx.insert("content_len".to_string(), "1024".to_string());

        record_with_context(
            sid,
            DecisionType::Continue,
            "has_tool_calls",
            "3 个工具调用待执行",
            1,
            ctx,
        );

        let entries = get_entries(sid);
        assert_eq!(
            entries[0].reason.context.get("tool_count"),
            Some(&"3".to_string())
        );
        cleanup(sid);
    }

    #[test]
    fn test_stats_by_type() {
        let sid = "test_dj_stats";
        cleanup(sid);

        init_session(sid);
        record(sid, DecisionType::Continue, "t1", "d1", 1);
        record(sid, DecisionType::Continue, "t2", "d2", 2);
        record(sid, DecisionType::Final, "t3", "d3", 3);
        record(sid, DecisionType::ThinkOnly, "t4", "d4", 4);

        let stats = stats_by_type(sid);
        assert_eq!(*stats.get("Continue").unwrap(), 2);
        assert_eq!(*stats.get("Final").unwrap(), 1);
        assert_eq!(*stats.get("ThinkOnly").unwrap(), 1);
        cleanup(sid);
    }

    #[test]
    fn test_forget() {
        let sid = "test_dj_forget";
        cleanup(sid);

        init_session(sid);
        record(sid, DecisionType::Final, "t", "d", 1);
        assert_eq!(entry_count(sid), 1);

        forget(sid);
        assert_eq!(entry_count(sid), 0);
    }

    #[test]
    fn test_max_entries_limit() {
        let sid = "test_dj_limit";
        cleanup(sid);

        init_session(sid);
        // 记录超过上限的条目
        for i in 0..600 {
            record(sid, DecisionType::Continue, "t", "d", i);
        }

        // 应被限制为 500 条
        assert_eq!(entry_count(sid), 500);

        let entries = get_entries(sid);
        // 最早的条目应被丢弃，序号从 101 开始
        assert_eq!(entries[0].seq, 101);
        cleanup(sid);
    }

    #[test]
    fn test_summary_report() {
        let sid = "test_dj_report";
        cleanup(sid);

        init_session(sid);
        record(
            sid,
            DecisionType::Final,
            "finish_reason=stop",
            "正常完成",
            1,
        );

        let report = summary_report(sid);
        assert!(report.contains("决策日志摘要"));
        assert!(report.contains("Final"));
        assert!(report.contains("正常完成"));
        cleanup(sid);
    }

    #[test]
    fn test_summary_report_uninitialized() {
        let sid = "test_dj_uninit";
        cleanup(sid);

        let report = summary_report(sid);
        assert!(report.contains("未初始化"));
    }

    #[test]
    fn test_auto_init_on_record() {
        let sid = "test_dj_auto_init";
        cleanup(sid);

        // 不调用 init_session 直接 record，应自动初始化
        record(sid, DecisionType::Final, "t", "d", 1);
        assert_eq!(entry_count(sid), 1);
        cleanup(sid);
    }

    #[test]
    fn test_multiple_sessions_isolated() {
        let sid1 = "test_dj_iso_1";
        let sid2 = "test_dj_iso_2";
        cleanup(sid1);
        cleanup(sid2);

        init_session(sid1);
        init_session(sid2);

        record(sid1, DecisionType::Final, "t", "d", 1);
        record(sid2, DecisionType::Continue, "t", "d", 1);
        record(sid2, DecisionType::Final, "t", "d", 2);

        assert_eq!(entry_count(sid1), 1);
        assert_eq!(entry_count(sid2), 2);

        cleanup(sid1);
        cleanup(sid2);
    }

    #[test]
    fn test_all_sessions_lists_active_session_ids() {
        // R10-DEEP-014: all_sessions 用于 /progress 命令枚举活跃会话。
        // 注意：全局注册表可能被其他测试污染，所以用 "包含" 而非 "等于" 断言。
        let sid = "test_dj_all_sessions_r10_deep_014";
        cleanup(sid);

        init_session(sid);
        record(sid, DecisionType::Final, "t", "d", 1);

        let sessions = all_sessions();
        assert!(
            sessions.iter().any(|s| s == sid),
            "all_sessions 应包含刚记录的会话 {}，实际: {:?}",
            sid,
            sessions
        );

        cleanup(sid);
    }

    #[test]
    fn test_all_sessions_empty_after_forget() {
        let sid = "test_dj_all_sessions_forget";
        cleanup(sid);
        init_session(sid);
        record(sid, DecisionType::Continue, "t", "d", 1);
        // 确保存在
        assert!(all_sessions().iter().any(|s| s == sid));
        // forget 后应不再出现
        forget(sid);
        assert!(!all_sessions().iter().any(|s| s == sid));
    }
}
