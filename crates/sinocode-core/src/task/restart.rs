// =============================================================================
// Task Graph - 重启恢复（规划 §M5）
// =============================================================================
// 职责边界（严格按规划 §M5 第 1、2 条）：
// 1. 启动时回放事件流重建图（由调用方用 `TaskGraph::replay` 完成），
//    本模块据此推导「重启后需要怎么做」，对 `abandon_on_restart` 的任务
//    标记中止，并**级联到其普通子任务**；
// 2. 重启次数超限 → `RestartLimit` 阻塞。
//
// 铁律：本模块不直接改图。它只**产出待追加的事件行**，由调用方逐条原子落盘
// 后再回放。这样「图 = 事件流投影」的不变式在重启路径上同样成立。
//
// seq 分配：调用方传入 `next_seq`（磁盘上已有的最大 seq + 1），本模块按
// 「父任务先于子任务」的顺序自增分配，保证 `Created` 先行、父先于子的回放顺序。

use std::collections::BTreeSet;

use super::graph::TaskGraph;
use super::ids::TaskId;
use super::sched::Scheduler;
use super::state::TaskState;
use super::types::{OutcomeStatus, TaskEvent, TaskEventLine, TaskOutcome};

/// 重启恢复计划：一批按序待追加的事件 + 恢复摘要。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RestartPlan {
    /// 待追加事件（seq 已分配，按回放顺序排列）。
    pub events: Vec<TaskEventLine>,
    /// 因 `abandon_on_restart` 被中止的任务（含级联子任务）。
    pub abandoned: Vec<TaskId>,
    /// 因重启次数超限而阻塞的任务。
    pub blocked_by_restart_limit: Vec<TaskId>,
    /// 需要恢复正常执行的任务（仍可运行、未命中策略）。
    pub resumed: Vec<TaskId>,
}

impl RestartPlan {
    /// 是否无需任何写入（正常退出、无未完成任务）。
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// 重启恢复策略。
#[derive(Debug, Clone)]
pub struct RestartPolicy {
    /// 重启次数上限（`restarts > limit` 即阻塞）。
    pub restart_limit: u32,
    /// 中止原因文案（写入 `abort_reason`，便于审计）。
    pub abort_reason: String,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            restart_limit: Scheduler::<super::sched::SystemClock>::DEFAULT_RESTART_LIMIT,
            abort_reason: "restart_safety_policy: abandon_on_restart".to_string(),
        }
    }
}

/// 推导重启恢复计划（纯函数：只读图，输出事件，不改图、不落盘）。
///
/// `next_seq` 为磁盘上待分配的第一个 seq。
pub fn plan_restart(
    graph: &TaskGraph,
    next_seq: u64,
    now_ts: i64,
    policy: &RestartPolicy,
) -> RestartPlan {
    let mut plan = RestartPlan::default();
    let mut seq = next_seq;

    // 1. 重启超限的任务：不中止，仅记录阻塞（由调度器给出 `RestartLimit`）。
    for record in graph.tasks() {
        if record.restarts > policy.restart_limit {
            plan.blocked_by_restart_limit.push(record.id.clone());
        }
    }

    // 2. `abandon_on_restart` 且仍存活 → 中止自身 + 级联全部后代（BFS 顺序，父先于子）。
    let mut abandoned: BTreeSet<TaskId> = BTreeSet::new();
    for record in graph.tasks() {
        if !record.abandon_on_restart || !record.state.is_live() {
            continue;
        }
        if abandoned.contains(&record.id) {
            continue;
        }
        // 自身在前，其后代在后
        let mut queue: Vec<TaskId> = vec![record.id.clone()];
        queue.extend(graph.descendants(&record.id));
        for id in queue {
            let Some(target) = graph.get(&id) else {
                continue;
            };
            if !target.state.is_live() {
                continue;
            }
            if !abandoned.insert(id.clone()) {
                continue;
            }
            // 中止标记（幂等：已标记则不重复写）
            if !target.abort_requested {
                plan.events.push(TaskEventLine::new(
                    seq,
                    now_ts,
                    id.clone(),
                    TaskEvent::AbortRequested {
                        reason: Some(policy.abort_reason.clone()),
                    },
                ));
                seq += 1;
            }
            // 中止后立即产出终态；有存活子任务时由图自行落为 `Completing`
            plan.events.push(TaskEventLine::new(
                seq,
                now_ts,
                id.clone(),
                TaskEvent::Outcome {
                    outcome: TaskOutcome {
                        status: OutcomeStatus::Aborted,
                        message: Some(policy.abort_reason.clone()),
                    },
                },
            ));
            seq += 1;
            plan.abandoned.push(id);
        }
    }

    // 3. 其余仍可运行的任务：恢复执行（不含已中止、不含超限阻塞）。
    for record in graph.tasks() {
        if !record.state.is_runnable() {
            continue;
        }
        if abandoned.contains(&record.id) || plan.blocked_by_restart_limit.contains(&record.id) {
            continue;
        }
        plan.resumed.push(record.id.clone());
    }

    plan
}

/// 重启后某个任务是否应按「未完成」处理（用于摘要与日志）。
pub fn is_unsettled(state: &TaskState) -> bool {
    !matches!(state, TaskState::Terminal(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::ids::ConversationId;
    use crate::task::state::JoinPolicy;
    use crate::task::types::{TaskOwnership, TaskRecord};

    fn tid(name: &str) -> TaskId {
        TaskId::new(name).unwrap()
    }

    fn cid(name: &str) -> ConversationId {
        ConversationId::new(name).unwrap()
    }

    fn record(id: &str, parent: Option<&str>, state: TaskState) -> TaskRecord {
        let conversation = cid(&format!("chat-{id}"));
        TaskRecord {
            id: tid(id),
            kind: "implement".to_string(),
            ownership: match parent {
                Some(p) => TaskOwnership::Task { parent: tid(p) },
                None => TaskOwnership::Conversation {
                    conversation: conversation.clone(),
                },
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
            graph
                .apply_line(&TaskEventLine::new(
                    seq as u64,
                    0,
                    rec.id.clone(),
                    TaskEvent::Created {
                        record: Box::new(rec),
                    },
                ))
                .unwrap();
        }
        graph
    }

    fn running(_id: &str) -> TaskState {
        TaskState::Running {
            phase: "work".to_string(),
        }
    }

    #[test]
    fn abandon_on_restart_cascades_to_children() {
        let mut parent = record("p", None, running("p"));
        parent.abandon_on_restart = true;
        let child = record("c1", Some("p"), running("c1"));
        let grandchild = record("c2", Some("c1"), running("c2"));
        let graph = graph_of(vec![parent, child, grandchild]);

        let plan = plan_restart(&graph, 100, 0, &RestartPolicy::default());

        assert_eq!(
            plan.abandoned,
            vec![tid("p"), tid("c1"), tid("c2")],
            "中止必须级联到全部后代"
        );
        // 每个任务两行事件：AbortRequested + Outcome
        assert_eq!(plan.events.len(), 6);
        assert_eq!(plan.events[0].seq, 100);
        assert_eq!(plan.events[5].seq, 105);
        assert!(plan.events.iter().all(|l| l.seq >= 100));

        // 事件可被回放且不报错，图与「按计划落盘后回放」一致
        let mut replay_all: Vec<TaskEventLine> = (0..3)
            .map(|i| {
                TaskEventLine::new(
                    i,
                    0,
                    tid(&["p", "c1", "c2"][i as usize]),
                    TaskEvent::Created {
                        record: Box::new(match i {
                            0 => {
                                let mut r = record("p", None, running("p"));
                                r.abandon_on_restart = true;
                                r
                            }
                            1 => record("c1", Some("p"), running("c1")),
                            _ => record("c2", Some("c1"), running("c2")),
                        }),
                    },
                )
            })
            .collect();
        replay_all.extend(plan.events.clone());
        let after = TaskGraph::replay(replay_all.iter());
        assert_eq!(after.skipped, 0, "恢复事件必须全部可回放");

        // 父任务因仍有存活子任务 → 先 Completing；子任务自身落 Terminal
        assert!(matches!(
            after.graph.get(&tid("p")).unwrap().state,
            TaskState::Completing { .. }
        ));
        assert!(matches!(
            after.graph.get(&tid("c2")).unwrap().state,
            TaskState::Terminal(_)
        ));
        assert!(plan.resumed.is_empty());
    }

    #[test]
    fn tasks_without_the_flag_are_resumed() {
        let graph = graph_of(vec![record("a", None, running("a"))]);
        let plan = plan_restart(&graph, 10, 0, &RestartPolicy::default());
        assert!(plan.events.is_empty(), "未命中策略不得写入任何事件");
        assert_eq!(plan.resumed, vec![tid("a")]);
        assert!(plan.abandoned.is_empty());
    }

    #[test]
    fn restarts_over_limit_are_blocked_not_abandoned() {
        let mut rec = record("a", None, running("a"));
        rec.restarts = 9;
        let graph = graph_of(vec![rec]);
        let plan = plan_restart(&graph, 0, 0, &RestartPolicy::default());

        assert_eq!(plan.blocked_by_restart_limit, vec![tid("a")]);
        assert!(plan.abandoned.is_empty(), "超限只阻塞，不应擅自中止");
        assert!(plan.resumed.is_empty());
        assert!(plan.events.is_empty());
    }

    #[test]
    fn terminal_tasks_are_untouched() {
        let mut done = record("a", None, running("a"));
        done.abandon_on_restart = true;
        done.state = TaskState::Terminal(TaskOutcome::completed());
        let graph = graph_of(vec![done]);
        let plan = plan_restart(&graph, 0, 0, &RestartPolicy::default());
        assert!(plan.is_empty());
        assert!(plan.abandoned.is_empty());
    }

    #[test]
    fn already_aborted_task_does_not_duplicate_abort_event() {
        let mut rec = record("a", None, running("a"));
        rec.abandon_on_restart = true;
        rec.abort_requested = true;
        rec.abort_reason = Some("earlier".to_string());
        let graph = graph_of(vec![rec]);
        let plan = plan_restart(&graph, 0, 0, &RestartPolicy::default());

        let aborts = plan
            .events
            .iter()
            .filter(|l| matches!(l.event, TaskEvent::AbortRequested { .. }))
            .count();
        assert_eq!(aborts, 0, "中止标记写两次会造成无谓持久化");
        assert_eq!(plan.abandoned, vec![tid("a")]);
    }

    #[test]
    fn waiting_dependencies_are_preserved() {
        let mut dep = record("dep", None, running("dep"));
        dep.abandon_on_restart = true;
        let waiter = record(
            "w",
            None,
            TaskState::Waiting {
                phase: "wait".to_string(),
                on: vec![tid("dep")],
                policy: JoinPolicy::FailFast,
            },
        );
        let graph = graph_of(vec![dep, waiter]);
        let plan = plan_restart(&graph, 0, 0, &RestartPolicy::default());
        // 等待者本身未命中策略 → 恢复；其依赖被中止，由调度器按策略判定
        assert_eq!(plan.resumed, vec![tid("w")]);
        assert_eq!(plan.abandoned, vec![tid("dep")]);
    }
}
