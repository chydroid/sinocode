// =============================================================================
// Task Graph - M1 验收测试
// =============================================================================
// 覆盖规划 §M1 验收：
// - `replay` 对空流、单任务、多任务、非法事件（seq 乱序/重复）均给出确定结果
// - 老会话文件（无 task 行）加载后任务图为空且不报错
// - 截断/脏行能被识别并跳过，不污染图
//
// 覆盖规划 §M2 验收：
// - 每条归属不变式一个反例
// - JoinPolicy 与 `Completing` 判定

use super::graph::TaskGraph;
use super::ids::{ConversationId, TaskId, ROOT_CONVERSATION_ID};
use super::state::{JoinPolicy, TaskState};
use super::types::{
    OutcomeStatus, TaskEvent, TaskEventLine, TaskOutcome, TaskOwnership, TaskRecord,
};

fn tid(name: &str) -> TaskId {
    TaskId::new(name).expect("测试用 ID 非空")
}

fn cid(name: &str) -> ConversationId {
    ConversationId::new(name).expect("测试用 ID 非空")
}

fn record(id: &str, conversation: &str, conversations: &[&str]) -> TaskRecord {
    TaskRecord {
        id: tid(id),
        kind: "implement".to_string(),
        ownership: TaskOwnership::Conversation {
            conversation: cid(conversation),
        },
        conversation_id: cid(conversation),
        conversations: conversations.iter().map(|c| cid(c)).collect(),
        background: false,
        abandon_on_restart: false,
        abort_requested: false,
        abort_reason: None,
        restarts: 0,
        checkpoint: serde_json::Value::Null,
        state: TaskState::Pending {
            phase: "init".to_string(),
        },
    }
}

/// 构造「子任务」记录（owner = 父任务）
fn child_record(id: &str, parent: &str, conversation: &str) -> TaskRecord {
    TaskRecord {
        ownership: TaskOwnership::Task {
            parent: tid(parent),
        },
        ..record(id, conversation, &[])
    }
}

fn line(seq: u64, task: &str, event: TaskEvent) -> TaskEventLine {
    TaskEventLine::new(seq, 1_700_000_000_000 + seq as i64, tid(task), event)
}

fn created(seq: u64, rec: TaskRecord) -> TaskEventLine {
    let id = rec.id.to_string();
    line(
        seq,
        &id,
        TaskEvent::Created {
            record: Box::new(rec),
        },
    )
}

// ---------------------------------------------------------------------------
// 基础回放
// ---------------------------------------------------------------------------

#[test]
fn replay_of_empty_stream_yields_empty_graph() {
    let lines: Vec<TaskEventLine> = Vec::new();
    let outcome = TaskGraph::replay(lines.iter());
    assert!(outcome.graph.is_empty());
    assert_eq!(outcome.skipped, 0);
    assert_eq!(outcome.last_seq, None);
}

#[test]
fn replay_single_created_task() {
    let lines = [created(0, record("t1", "chat-a", &["chat-a"]))];
    let outcome = TaskGraph::replay(lines.iter());

    assert_eq!(outcome.graph.len(), 1);
    assert_eq!(outcome.skipped, 0);
    assert_eq!(outcome.last_seq, Some(0));
    let task = outcome.graph.get(&tid("t1")).expect("任务应存在");
    assert_eq!(task.kind, "implement");
    assert_eq!(task.conversation_id, cid("chat-a"));
}

#[test]
fn replay_multiple_tasks_and_conversation_index() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        created(1, record("t2", "chat-b", &["chat-b"])),
        created(2, child_record("t3", "t1", "chat-a")),
    ];
    let outcome = TaskGraph::replay(lines.iter());

    assert_eq!(outcome.graph.len(), 3);
    assert_eq!(outcome.graph.tasks_in_conversation(&cid("chat-a")).len(), 1);
    assert_eq!(outcome.graph.tasks_in_conversation(&cid("chat-b")).len(), 1);
    assert_eq!(outcome.graph.children_of(&tid("t1")).len(), 1);
}

#[test]
fn replay_skips_duplicated_seq() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        created(0, record("t2", "chat-b", &["chat-b"])), // seq 重复
    ];
    let outcome = TaskGraph::replay(lines.iter());

    assert_eq!(outcome.graph.len(), 1, "重复 seq 的行必须被跳过");
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn replay_skips_out_of_order_seq() {
    let lines = [
        created(5, record("t1", "chat-a", &["chat-a"])),
        created(2, record("t2", "chat-b", &["chat-b"])), // 乱序
    ];
    let outcome = TaskGraph::replay(lines.iter());

    assert_eq!(outcome.graph.len(), 1);
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn replay_skips_non_task_event_lines() {
    let mut bogus = created(0, record("t1", "chat-a", &["chat-a"]));
    bogus.typ = "message".to_string();
    let outcome = TaskGraph::replay([bogus].iter());

    assert!(outcome.graph.is_empty());
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn replay_is_deterministic_for_same_input() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        line(
            1,
            "t1",
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "work".to_string(),
                },
                phase: Some("work".to_string()),
            },
        ),
    ];
    let a = TaskGraph::replay(lines.iter());
    let b = TaskGraph::replay(lines.iter());
    assert_eq!(a, b);
}

// ---------------------------------------------------------------------------
// M2：归属不变式反例
// ---------------------------------------------------------------------------

#[test]
fn invariant_task_ownership_cannot_claim_root_conversation() {
    let mut rec = record("t1", "chat-a", &[]);
    rec.conversation_id = cid(ROOT_CONVERSATION_ID);
    rec.ownership = TaskOwnership::Task {
        parent: tid("parent"),
    };

    let outcome = TaskGraph::replay([created(0, rec)].iter());
    assert!(outcome.graph.is_empty(), "任务拥有 root 对话必须被拒绝");
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn invariant_conversation_owned_only_by_one_task() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        created(1, record("t2", "chat-a", &["chat-a"])), // 同一对话第二个拥有者
    ];
    let outcome = TaskGraph::replay(lines.iter());

    assert_eq!(outcome.graph.len(), 1, "第二拥有者必须被拒绝");
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn invariant_child_requires_existing_parent() {
    let lines = [created(0, child_record("t9", "ghost", "chat-a"))];
    let outcome = TaskGraph::replay(lines.iter());
    assert!(outcome.graph.is_empty(), "父任务不存在时必须拒绝");
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn duplicate_task_creation_is_rejected() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        created(1, record("t1", "chat-a", &["chat-a"])),
    ];
    let outcome = TaskGraph::replay(lines.iter());
    assert_eq!(outcome.graph.len(), 1);
    assert_eq!(outcome.skipped, 1);
}

#[test]
fn unknown_task_state_change_is_rejected() {
    let lines = [line(
        0,
        "ghost",
        TaskEvent::StateChanged {
            state: TaskState::Running {
                phase: "x".to_string(),
            },
            phase: None,
        },
    )];
    let outcome = TaskGraph::replay(lines.iter());
    assert!(outcome.graph.is_empty());
    assert_eq!(outcome.skipped, 1);
}

// ---------------------------------------------------------------------------
// M2：状态迁移与 Completing 分离
// ---------------------------------------------------------------------------

#[test]
fn terminal_state_rejects_further_transition() {
    let mut graph = TaskGraph::new();
    graph
        .apply_line(&created(0, record("t1", "chat-a", &["chat-a"])))
        .unwrap();
    graph
        .apply_line(&line(
            1,
            "t1",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ))
        .unwrap();
    let err = graph
        .apply_line(&line(
            2,
            "t1",
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "again".to_string(),
                },
                phase: None,
            },
        ))
        .expect_err("终态后不得再迁移");
    assert!(matches!(
        err,
        super::graph::GraphError::InvalidTransition { .. }
    ));
}

#[test]
fn outcome_with_live_children_enters_completing() {
    let lines = [
        created(0, record("parent", "chat-a", &["chat-a"])),
        created(1, child_record("kid", "parent", "chat-b")),
        line(
            2,
            "parent",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ),
    ];
    let outcome = TaskGraph::replay(lines.iter());

    let parent = outcome.graph.get(&tid("parent")).unwrap();
    assert!(
        matches!(parent.state, TaskState::Completing { .. }),
        "有存活子任务时必须停留在 completing，实际: {:?}",
        parent.state
    );
    assert!(parent.state.has_outcome());
    assert!(!parent.state.is_runnable(), "completing 不参与调度");
}

#[test]
fn outcome_without_children_goes_terminal() {
    let lines = [
        created(0, record("t1", "chat-a", &["chat-a"])),
        line(
            1,
            "t1",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ),
    ];
    let outcome = TaskGraph::replay(lines.iter());
    let task = outcome.graph.get(&tid("t1")).unwrap();
    assert!(matches!(task.state, TaskState::Terminal(_)));
}

#[test]
fn completing_rejects_checkpoint_change() {
    let mut graph = TaskGraph::new();
    graph
        .apply_line(&created(0, record("parent", "chat-a", &["chat-a"])))
        .unwrap();
    graph
        .apply_line(&created(1, child_record("kid", "parent", "chat-b")))
        .unwrap();
    graph
        .apply_line(&line(
            2,
            "parent",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ))
        .unwrap();

    let err = graph
        .apply_line(&line(
            3,
            "parent",
            TaskEvent::Checkpoint {
                checkpoint: serde_json::json!({"step": 2}),
            },
        ))
        .expect_err("completing 期间不得写 checkpoint");
    assert!(matches!(
        err,
        super::graph::GraphError::CompletingRejectsCheckpoint(_)
    ));
}

#[test]
fn settle_completing_waits_for_children() {
    let lines = [
        created(0, record("parent", "chat-a", &["chat-a"])),
        created(1, child_record("kid", "parent", "chat-b")),
        line(
            2,
            "parent",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ),
    ];
    let mut outcome = TaskGraph::replay(lines.iter());
    assert_eq!(
        outcome.graph.settle_completing(&tid("parent")).unwrap(),
        None
    );

    // 子任务进入终态后，父任务可收尾
    outcome
        .graph
        .apply_line(&line(
            3,
            "kid",
            TaskEvent::Outcome {
                outcome: TaskOutcome::completed(),
            },
        ))
        .unwrap();
    let settled = outcome.graph.settle_completing(&tid("parent")).unwrap();
    assert!(matches!(settled, Some(TaskState::Terminal(_))));
}

#[test]
fn descendants_include_indirect_children() {
    let lines = [
        created(0, record("root-task", "chat-a", &["chat-a"])),
        created(1, child_record("kid", "root-task", "chat-b")),
        created(2, child_record("grandkid", "kid", "chat-c")),
    ];
    let outcome = TaskGraph::replay(lines.iter());
    let ids: Vec<String> = outcome
        .graph
        .descendants(&tid("root-task"))
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    assert_eq!(ids, vec!["grandkid".to_string(), "kid".to_string()]);
}

#[test]
fn join_policy_roundtrips() {
    let state = TaskState::Waiting {
        phase: "join".to_string(),
        on: vec![tid("a"), tid("b")],
        policy: JoinPolicy::AllSettled,
    };
    let json = serde_json::to_string(&state).unwrap();
    let back: TaskState = serde_json::from_str(&json).unwrap();
    assert_eq!(back, state);
}

#[test]
fn terminal_state_helper_carries_status() {
    let state = super::graph::terminal_from(OutcomeStatus::Failed, Some("boom".into()));
    let out = state.outcome().expect("应为终态");
    assert_eq!(out.status, OutcomeStatus::Failed);
    assert_eq!(out.message.as_deref(), Some("boom"));
}
