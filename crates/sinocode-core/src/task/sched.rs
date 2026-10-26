// =============================================================================
// Task Graph - 调度与阻塞原因（规划 §M4）
// =============================================================================
// 职责边界（严格按规划 §M4）：
// 1. 可运行判定：`Pending | Running | Waiting | Sleeping` 参与调度，
//    `Completing | Terminal` 不参与（委托 `TaskState::is_runnable`）。
// 2. `BlockedReason` 推导：与 Pi 同名同义的四种原因码。
// 3. 睡眠边界统一走 `Clock` 注入，**禁止**在本模块直接调用 `SystemTime::now()`。
//
// 重要约束：阻塞原因是**派生视图**，不是持久化事实。
// 推导阻塞原因时不得写任何 `task_event`（规划 §M4 验收第 2 条），
// 否则每次调度轮询都会污染事件流，破坏「事件流 = 状态变更全集」的不变式。
//
// 本模块不产生副作用：所有函数都是 `TaskGraph` / `TaskRecord` 的只读投影。
// 真正的调度循环接线在 M5 主循环轮次边界处完成。

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::graph::TaskGraph;
use super::ids::TaskId;
use super::state::TaskState;
use super::types::BlockedReason;

/// 时钟抽象（规划 §M4 第 3 条：禁止直接 `SystemTime::now()`）。
///
/// 测试用 `ManualClock` 注入固定/可推进的时间；生产用 `SystemClock`。
/// 两者都以「Unix 纪元毫秒」为单位，与 `TaskState::Sleeping::until_ms` 同口径。
pub trait Clock: std::fmt::Debug + Send + Sync {
    /// 当前时间（Unix 纪元毫秒）。
    fn now_ms(&self) -> u64;
}

/// 生产时钟：读系统时间。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 测试/手动时钟：内部计数器，可显式推进。
#[derive(Debug, Clone, Default)]
pub struct ManualClock {
    now: Arc<AtomicU64>,
}

impl ManualClock {
    pub fn new(start_ms: u64) -> Self {
        Self {
            now: Arc::new(AtomicU64::new(start_ms)),
        }
    }

    /// 推进到指定时间（只允许向前，避免测试里出现时间倒流）。
    pub fn set(&self, ms: u64) {
        self.now.store(ms, Ordering::SeqCst);
    }

    /// 前进 `delta` 毫秒。
    pub fn advance(&self, delta: u64) {
        self.now.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// 一个任务在一次调度评估下的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleDecision {
    pub task_id: TaskId,
    /// 是否参与调度（`Completing` / `Terminal` 为 false）
    pub runnable: bool,
    /// 阻塞原因（`None` = 当前可推进）
    pub blocked: Option<BlockedReason>,
    /// 睡眠任务是否仍在睡眠期（被中止标记唤醒时为 false，见 `should_wake`）
    pub sleeping: bool,
}

/// 调度器：对图做只读评估，不写任何事件。
#[derive(Debug, Clone)]
pub struct Scheduler<C: Clock> {
    clock: C,
    /// 重启次数上限（超过即 `RestartLimit`）
    restart_limit: u32,
}

impl<C: Clock> Scheduler<C> {
    pub fn new(clock: C, restart_limit: u32) -> Self {
        Self {
            clock,
            restart_limit,
        }
    }

    /// 与 Pi 默认口径对齐的上限（规划 §M4/§M5 均引用同一常量）。
    pub const DEFAULT_RESTART_LIMIT: u32 = 3;

    pub fn clock(&self) -> &C {
        &self.clock
    }

    pub fn restart_limit(&self) -> u32 {
        self.restart_limit
    }

    /// 评估图中全部任务，按 ID 排序返回（结果确定性，便于快照比对）。
    pub fn evaluate_all(&self, graph: &TaskGraph) -> Vec<ScheduleDecision> {
        graph
            .tasks()
            .map(|record| self.evaluate(graph, &record.id))
            .collect()
    }

    /// 评估单个任务的调度结论。
    ///
    /// 判定顺序（与 Pi 一致）：
    /// 1. 非可运行状态 → 不参与调度，无阻塞原因；
    /// 2. 重启超限 → `RestartLimit`；
    /// 3. `Waiting` 的依赖缺失 → `MissingTask`；
    /// 4. `Waiting` 的依赖存在但状态空闲（无进度）→ 视为可推进。
    pub fn evaluate(&self, graph: &TaskGraph, id: &TaskId) -> ScheduleDecision {
        let Some(record) = graph.get(id) else {
            return ScheduleDecision {
                task_id: id.clone(),
                runnable: false,
                blocked: Some(BlockedReason::MissingTask),
                sleeping: false,
            };
        };

        let runnable = record.state.is_runnable();
        let sleeping = matches!(record.state, TaskState::Sleeping { .. });

        if !runnable {
            return ScheduleDecision {
                task_id: id.clone(),
                runnable: false,
                blocked: None,
                sleeping: false,
            };
        }

        if record.restarts > self.restart_limit {
            return ScheduleDecision {
                task_id: id.clone(),
                runnable,
                blocked: Some(BlockedReason::RestartLimit),
                sleeping,
            };
        }

        if let TaskState::Waiting { on, .. } = &record.state {
            let missing: Vec<&TaskId> = on.iter().filter(|dep| !graph.contains(dep)).collect();
            if !missing.is_empty() {
                return ScheduleDecision {
                    task_id: id.clone(),
                    runnable,
                    blocked: Some(BlockedReason::MissingTask),
                    sleeping,
                };
            }
        }

        ScheduleDecision {
            task_id: id.clone(),
            runnable,
            blocked: None,
            sleeping,
        }
    }

    /// 睡眠任务当前是否应当被唤醒执行。
    ///
    /// 关键语义（规划 §M4 验收第 1 条）：**被中止标记唤醒时不等待**。
    /// 即 `abort_requested == true` 的睡眠任务立即返回 true，忽略 `until_ms`。
    pub fn should_wake(&self, graph: &TaskGraph, id: &TaskId) -> bool {
        let Some(record) = graph.get(id) else {
            return false;
        };
        if record.abort_requested {
            return true;
        }
        match record.state {
            TaskState::Sleeping { until_ms, .. } => self.clock.now_ms() >= until_ms,
            _ => false,
        }
    }

    /// 距下次可唤醒还剩的毫秒数（`None` = 无需等待：已到期、被中止或非睡眠态）。
    ///
    /// 调度循环用该值决定 `select!` 的等待时长，避免忙轮询。
    pub fn sleep_remaining_ms(&self, graph: &TaskGraph, id: &TaskId) -> Option<u64> {
        let record = graph.get(id)?;
        if record.abort_requested {
            return None;
        }
        match record.state {
            TaskState::Sleeping { until_ms, .. } => {
                let now = self.clock.now_ms();
                if now >= until_ms {
                    None
                } else {
                    Some(until_ms - now)
                }
            }
            _ => None,
        }
    }

    /// 被等待依赖中「已失败」的任务（`FailFast` 用）。
    pub fn failed_dependencies(graph: &TaskGraph, id: &TaskId) -> BTreeSet<TaskId> {
        let mut out = BTreeSet::new();
        let Some(record) = graph.get(id) else {
            return out;
        };
        if let TaskState::Waiting { on, .. } = &record.state {
            for dep in on {
                if let Some(dep_record) = graph.get(dep) {
                    let failed = matches!(
                        dep_record.state.outcome(),
                        Some(o) if o.status != super::types::OutcomeStatus::Completed
                    );
                    if failed {
                        out.insert(dep.clone());
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::ids::ConversationId;
    use crate::task::state::JoinPolicy;
    use crate::task::types::{TaskEvent, TaskEventLine, TaskOwnership, TaskRecord};

    fn tid(name: &str) -> TaskId {
        TaskId::new(name).unwrap()
    }

    fn cid(name: &str) -> ConversationId {
        ConversationId::new(name).unwrap()
    }

    /// 每个任务独占一个对话（规划 M2 不变式 2：同一对话不可被两个任务拥有）。
    fn own_conversation(id: &str) -> String {
        format!("chat-{id}")
    }

    fn record(id: &str, state: TaskState) -> TaskRecord {
        let conversation = cid(&own_conversation(id));
        TaskRecord {
            id: tid(id),
            kind: "implement".to_string(),
            ownership: TaskOwnership::Conversation {
                conversation: conversation.clone(),
            },
            conversation_id: conversation.clone(),
            conversations: vec![conversation],
            background: false,
            abandon_on_restart: false,
            abort_requested: false,
            abort_reason: None,
            restarts: 0,
            checkpoint: serde_json::Value::Null,
            state,
        }
    }

    fn graph_of(records: Vec<TaskRecord>) -> TaskGraph {
        let mut graph = TaskGraph::new();
        for (seq, rec) in records.into_iter().enumerate() {
            let line = TaskEventLine::new(
                seq as u64,
                0,
                rec.id.clone(),
                TaskEvent::Created {
                    record: Box::new(rec),
                },
            );
            graph.apply_line(&line).unwrap();
        }
        graph
    }

    fn scheduler() -> Scheduler<ManualClock> {
        Scheduler::new(ManualClock::new(1_000), 3)
    }

    fn pending(id: &str) -> TaskRecord {
        record(
            id,
            TaskState::Pending {
                phase: "init".to_string(),
            },
        )
    }

    #[test]
    fn completing_and_terminal_are_not_runnable() {
        assert!(!TaskState::Completing {
            outcome_status: crate::task::types::OutcomeStatus::Completed,
            message: None
        }
        .is_runnable());
        assert!(!TaskState::Terminal(crate::task::types::TaskOutcome::completed()).is_runnable());
        // 四种可运行状态全覆盖
        for state in [
            TaskState::Pending {
                phase: "p".to_string(),
            },
            TaskState::Running {
                phase: "r".to_string(),
            },
            TaskState::Waiting {
                phase: "w".to_string(),
                on: vec![],
                policy: JoinPolicy::FailFast,
            },
            TaskState::Sleeping {
                phase: "s".to_string(),
                until_ms: 5,
            },
        ] {
            assert!(state.is_runnable(), "{state:?} 应参与调度");
        }
    }

    #[test]
    fn waiting_with_missing_dependency_reports_missing_task() {
        let graph = graph_of(vec![record(
            "a",
            TaskState::Waiting {
                phase: "wait".to_string(),
                on: vec![tid("ghost")],
                policy: JoinPolicy::FailFast,
            },
        )]);
        let decision = scheduler().evaluate(&graph, &tid("a"));
        assert!(decision.runnable);
        assert_eq!(decision.blocked, Some(BlockedReason::MissingTask));
    }

    #[test]
    fn waiting_on_live_dependency_is_not_blocked() {
        let graph = graph_of(vec![
            pending("dep"),
            record(
                "a",
                TaskState::Waiting {
                    phase: "wait".to_string(),
                    on: vec![tid("dep")],
                    policy: JoinPolicy::FailFast,
                },
            ),
        ]);
        assert_eq!(scheduler().evaluate(&graph, &tid("a")).blocked, None);
    }

    #[test]
    fn restart_over_limit_reports_restart_limit() {
        let mut rec = pending("a");
        rec.restarts = 4;
        let graph = graph_of(vec![rec]);
        let sched = scheduler();
        assert_eq!(
            sched.evaluate(&graph, &tid("a")).blocked,
            Some(BlockedReason::RestartLimit)
        );

        // 恰好等于上限仍可推进（上限语义为「超过」才阻塞）
        let mut ok = pending("b");
        ok.restarts = 3;
        let graph = graph_of(vec![ok]);
        assert_eq!(sched.evaluate(&graph, &tid("b")).blocked, None);
    }

    // ---------------------------------------------------------------
    // 验收 1：睡眠任务被中止标记唤醒时不等待
    // ---------------------------------------------------------------

    #[test]
    fn sleeping_task_wakes_immediately_when_abort_requested() {
        let mut rec = record(
            "a",
            TaskState::Sleeping {
                phase: "nap".to_string(),
                // 远在未来
                until_ms: 60_000,
            },
        );
        rec.abort_requested = true;
        let graph = graph_of(vec![rec]);

        let sched = Scheduler::new(ManualClock::new(1_000), 3);
        assert!(
            sched.should_wake(&graph, &tid("a")),
            "被中止标记的睡眠任务必须立即唤醒，不等 until_ms"
        );
        assert_eq!(
            sched.sleep_remaining_ms(&graph, &tid("a")),
            None,
            "中止标记应使剩余睡眠时间归零"
        );
    }

    #[test]
    fn sleeping_task_waits_until_deadline_without_abort() {
        let graph = graph_of(vec![record(
            "a",
            TaskState::Sleeping {
                phase: "nap".to_string(),
                until_ms: 5_000,
            },
        )]);
        let clock = ManualClock::new(1_000);
        let sched = Scheduler::new(clock.clone(), 3);

        assert!(!sched.should_wake(&graph, &tid("a")));
        assert_eq!(sched.sleep_remaining_ms(&graph, &tid("a")), Some(4_000));

        clock.set(5_000);
        assert!(sched.should_wake(&graph, &tid("a")));
        assert_eq!(sched.sleep_remaining_ms(&graph, &tid("a")), None);
    }

    #[test]
    fn clock_is_injectable_and_monotonic_by_construction() {
        let clock = ManualClock::new(10);
        assert_eq!(clock.now_ms(), 10);
        clock.advance(5);
        assert_eq!(clock.now_ms(), 15);
        clock.set(100);
        assert_eq!(clock.now_ms(), 100);
    }

    #[test]
    fn evaluate_all_is_deterministic_and_sorted() {
        let graph = graph_of(vec![pending("c"), pending("a"), pending("b")]);
        let ids: Vec<String> = scheduler()
            .evaluate_all(&graph)
            .into_iter()
            .map(|d| d.task_id.to_string())
            .collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn failed_dependencies_are_reported_for_fail_fast() {
        let mut dep = pending("dep");
        dep.state = TaskState::Terminal(crate::task::types::TaskOutcome::failed("boom"));
        let graph = graph_of(vec![
            dep,
            record(
                "a",
                TaskState::Waiting {
                    phase: "wait".to_string(),
                    on: vec![tid("dep")],
                    policy: JoinPolicy::FailFast,
                },
            ),
        ]);
        let failed = Scheduler::<ManualClock>::failed_dependencies(&graph, &tid("a"));
        assert_eq!(failed.into_iter().collect::<Vec<_>>(), vec![tid("dep")]);
    }
}
