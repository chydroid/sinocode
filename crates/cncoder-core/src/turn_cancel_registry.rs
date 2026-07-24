// =============================================================================
// CnCoder Core - 回合级取消信号注册表 (Turn Cancel Registry)
// =============================================================================
// 借鉴 jcode `turn_cancel_registry.rs`：
// - 进程级全局注册表，维护 session_id -> Vec<CancellationToken> 映射
// - 每个 turn 启动时注册自己的取消令牌，结束时 RAII 自动清理
// - 外部（如 stop_inference 命令）可查询并取消指定 session 的所有活跃 turn
//
// 解决的问题（jcode issue #428）：
//   当 agent mutex 被占用（如正在执行工具）时，用户的取消信号无法及时
//   传达给飞行中的 provider 流。通过全局注册表，stop_inference 无需获取
//   agent 锁即可触发取消，实现即时取消。
//
// 与 cncoder 现有 `cancellation_token` 机制互补：
//   - 现有机制：CancellationToken 通过 AppState.cancel_token 共享，依赖 state 对象
//   - 本注册表：进程级独立注册表，不依赖特定 state，支持多会话并行取消
// =============================================================================

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio_util::sync::CancellationToken;
use tracing::debug;

/// 进程级全局注册表：session_id -> 活跃 turn 的取消令牌列表
///
/// 使用 `Mutex<HashMap<String, Vec<RegisteredTurn>>>` 存储。
/// 仅在注册/注销/查询时短暂持锁，不阻塞 agent 主循环。
static REGISTRY: OnceLock<Mutex<HashMap<String, Vec<RegisteredTurn>>>> = OnceLock::new();

/// 已注册的 turn 信息
#[derive(Debug)]
struct RegisteredTurn {
    /// 取消令牌（clone 共享同一取消状态）
    token: CancellationToken,
    /// 注册时的序号（用于精确匹配注销）
    seq: u64,
}

/// 全局序号计数器（用于唯一标识每个注册的 turn）
static SEQ_COUNTER: OnceLock<std::sync::atomic::AtomicU64> = OnceLock::new();

/// 获取全局注册表的可变引用
fn registry() -> &'static Mutex<HashMap<String, Vec<RegisteredTurn>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 获取全局序号计数器
fn seq_counter() -> &'static std::sync::atomic::AtomicU64 {
    SEQ_COUNTER.get_or_init(|| std::sync::atomic::AtomicU64::new(0))
}

/// 生成下一个序号
fn next_seq() -> u64 {
    seq_counter().fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 注册一个活跃 turn 的取消令牌（借鉴 jcode `register_active_turn`）
///
/// 在 agent 主循环每次迭代（turn）开始时调用。返回 RAII guard，
/// guard drop 时自动从注册表移除该 turn。
///
/// # 参数
/// - `session_id`: 会话 ID
/// - `token`: 当前 turn 的 CancellationToken
///
/// # 返回
/// `ActiveTurnGuard`，drop 时自动注销
pub fn register_active_turn(session_id: &str, token: CancellationToken) -> ActiveTurnGuard {
    let seq = next_seq();
    let entry = RegisteredTurn {
        token: token.clone(),
        seq,
    };

    {
        let mut reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
        reg.entry(session_id.to_string())
            .or_insert_with(Vec::new)
            .push(entry);
    }

    debug!(
        "TurnCancelRegistry: 已注册 turn (session={}, seq={})",
        session_id, seq
    );

    ActiveTurnGuard {
        session_id: session_id.to_string(),
        seq,
        cancelled: false,
    }
}

/// 取消指定 session 的所有活跃 turn（借鉴 jcode `cancel_session_turns`）
///
/// 触发该 session 下所有已注册 turn 的 CancellationToken.cancel()。
/// 用于 `stop_inference` 命令：无需获取 agent 锁即可即时取消飞行中的请求。
///
/// # 返回
/// 被取消的 turn 数量
pub fn cancel_session(session_id: &str) -> usize {
    let cancelled_count = {
        let reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
        match reg.get(session_id) {
            Some(turns) => {
                for turn in turns {
                    turn.token.cancel();
                }
                turns.len()
            }
            None => 0,
        }
    };

    if cancelled_count > 0 {
        debug!(
            "TurnCancelRegistry: 已取消 session={} 的 {} 个活跃 turn",
            session_id, cancelled_count
        );
    }

    cancelled_count
}

/// 查询指定 session 的活跃 turn 数量
pub fn active_turn_count(session_id: &str) -> usize {
    let reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
    reg.get(session_id).map(|v| v.len()).unwrap_or(0)
}

/// 获取指定 session 的所有活跃 turn 的 CancellationToken（借鉴 jcode `active_turn_signals`）
///
/// 返回 token 的 clone，调用方可在 select! 中监听这些 token。
pub fn active_turn_tokens(session_id: &str) -> Vec<CancellationToken> {
    let reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
    match reg.get(session_id) {
        Some(turns) => turns.iter().map(|t| t.token.clone()).collect(),
        None => Vec::new(),
    }
}

/// 清理指定 session 的所有注册项（会话结束时调用）
pub fn forget_session(session_id: &str) {
    let removed = {
        let mut reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
        reg.remove(session_id)
    };

    if let Some(turns) = removed {
        debug!(
            "TurnCancelRegistry: 已清理 session={} 的 {} 个注册项",
            session_id,
            turns.len()
        );
    }
}

/// 清理所有已取消的 turn（定期调用，防止注册表膨胀）
///
/// 借鉴 jcode 的 guard drop 清理机制：虽然 `ActiveTurnGuard` drop 时
/// 会自动移除单个 turn，但若 guard 因 panic 未正常 drop，可能残留已取消的 turn。
/// 此函数作为兜底清理。
pub fn prune_cancelled_turns() -> usize {
    let mut pruned = 0;
    let mut reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");

    let empty_sessions: Vec<String> = reg
        .iter_mut()
        .filter_map(|(sid, turns)| {
            let before = turns.len();
            turns.retain(|t| !t.token.is_cancelled());
            pruned += before - turns.len();
            if turns.is_empty() {
                Some(sid.clone())
            } else {
                None
            }
        })
        .collect();

    for sid in empty_sessions {
        reg.remove(&sid);
    }

    if pruned > 0 {
        debug!("TurnCancelRegistry: 清理了 {} 个已取消的 turn", pruned);
    }

    pruned
}

/// RAII guard：turn 结束时自动从注册表移除（借鉴 jcode `ActiveTurnGuard`）
///
/// 在 agent 主循环每次迭代开始时通过 `register_active_turn` 创建，
/// 迭代结束时（正常返回或错误）drop 自动清理。
///
/// # 重要
/// guard 的 cancel flag 必须不能比 turn 寿命长。如果 turn 已被取消，
/// guard drop 时不应重置信号（避免影响下一个 turn 复用同一 token）。
pub struct ActiveTurnGuard {
    session_id: String,
    seq: u64,
    /// 是否已被显式取消（避免重复操作）
    cancelled: bool,
}

impl ActiveTurnGuard {
    /// 显式标记此 turn 已取消（用于 guard 提前释放前记录状态）
    pub fn mark_cancelled(&mut self) {
        self.cancelled = true;
    }

    /// 是否已被取消
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut reg = registry().lock().expect("TurnCancelRegistry mutex poisoned");
        if let Some(turns) = reg.get_mut(&self.session_id) {
            let before = turns.len();
            turns.retain(|t| t.seq != self.seq);
            let after = turns.len();

            if before != after {
                debug!(
                    "TurnCancelRegistry: turn 已注销 (session={}, seq={}, cancelled={})",
                    self.session_id, self.seq, self.cancelled
                );
            }

            // 如果 session 没有活跃 turn 了，移除空 entry
            if turns.is_empty() {
                reg.remove(&self.session_id);
            }
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_register_and_cancel_session() {
        // 清理可能的残留
        forget_session("test_register_and_cancel_session");

        let token1 = CancellationToken::new();
        let token2 = CancellationToken::new();

        let _guard1 = register_active_turn("test_register_and_cancel_session", token1.clone());
        let _guard2 = register_active_turn("test_register_and_cancel_session", token2.clone());

        assert_eq!(active_turn_count("test_register_and_cancel_session"), 2);
        assert!(!token1.is_cancelled());
        assert!(!token2.is_cancelled());

        let cancelled = cancel_session("test_register_and_cancel_session");
        assert_eq!(cancelled, 2);
        assert!(token1.is_cancelled());
        assert!(token2.is_cancelled());
    }

    #[test]
    fn test_guard_drop_removes_registration() {
        let token = CancellationToken::new();
        {
            let _guard = register_active_turn("test_guard_drop", token.clone());
            assert_eq!(active_turn_count("test_guard_drop"), 1);
        }
        // guard 已 drop，注册项应被移除
        assert_eq!(active_turn_count("test_guard_drop"), 0);
    }

    #[test]
    fn test_cancel_nonexistent_session() {
        let cancelled = cancel_session("nonexistent_session_12345");
        assert_eq!(cancelled, 0);
    }

    #[test]
    fn test_active_turn_tokens() {
        forget_session("test_active_turn_tokens");

        let token1 = CancellationToken::new();
        let token2 = CancellationToken::new();

        let _guard1 = register_active_turn("test_active_turn_tokens", token1.clone());
        let _guard2 = register_active_turn("test_active_turn_tokens", token2.clone());

        let tokens = active_turn_tokens("test_active_turn_tokens");
        assert_eq!(tokens.len(), 2);
    }

    #[test]
    fn test_multiple_sessions_isolated() {
        forget_session("test_multi_session_a");
        forget_session("test_multi_session_b");

        let token_a = CancellationToken::new();
        let token_b = CancellationToken::new();

        let _guard_a = register_active_turn("test_multi_session_a", token_a.clone());
        let _guard_b = register_active_turn("test_multi_session_b", token_b.clone());

        // 取消 session_a 不应影响 session_b
        cancel_session("test_multi_session_a");
        assert!(token_a.is_cancelled());
        assert!(!token_b.is_cancelled());
    }

    #[test]
    fn test_forget_session() {
        let token = CancellationToken::new();
        let _guard = register_active_turn("test_forget", token.clone());

        assert_eq!(active_turn_count("test_forget"), 1);

        forget_session("test_forget");
        assert_eq!(active_turn_count("test_forget"), 0);
    }

    #[test]
    fn test_prune_cancelled_turns() {
        forget_session("test_prune");

        let token1 = CancellationToken::new();
        let token2 = CancellationToken::new();

        // 手动注册两个 turn，其中 token1 已取消
        token1.cancel();

        let _guard1 = register_active_turn("test_prune", token1);
        let _guard2 = register_active_turn("test_prune", token2);

        assert_eq!(active_turn_count("test_prune"), 2);

        let pruned = prune_cancelled_turns();
        assert_eq!(pruned, 1);
        assert_eq!(active_turn_count("test_prune"), 1);
    }

    #[test]
    fn test_guard_mark_cancelled() {
        let token = CancellationToken::new();
        let mut guard = register_active_turn("test_mark_cancelled", token);
        assert!(!guard.is_cancelled());
        guard.mark_cancelled();
        assert!(guard.is_cancelled());
    }

    #[test]
    fn test_seq_is_unique() {
        forget_session("test_seq_unique");

        let s1 = next_seq();
        let s2 = next_seq();
        let s3 = next_seq();

        assert_ne!(s1, s2);
        assert_ne!(s2, s3);
        assert_ne!(s1, s3);
    }
}
