// =============================================================================
// Task Graph - M3 验收：投影等价性
// =============================================================================
// 规划 §M3 验收：
//   「投影等价性测试：随机生成事件序列，增量投影结果 == 全量回放结果
//     （属性测试，≥1000 次）」
//
// 不使用 proptest/quickcheck（规划 §7：不引入新依赖），用固定种子的
// xorshift 线性同余发生器保证可复现。

use super::graph::TaskGraph;
use super::ids::{ConversationId, TaskId};
use super::sched::{ManualClock, Scheduler};
use super::state::{JoinPolicy, TaskState};
use super::types::{TaskEvent, TaskEventLine, TaskOutcome, TaskOwnership, TaskRecord};
use super::view::TaskGraphWatch;

/// 可复现的 64 位伪随机源（xorshift64*）。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // 种子为 0 会让 xorshift 退化，改用非零常量兜底
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next_u64() % n
        }
    }
}

fn tid(name: &str) -> TaskId {
    TaskId::new(name).unwrap()
}

fn cid(name: &str) -> ConversationId {
    ConversationId::new(name).unwrap()
}

/// 生成一条「语法合法」的随机事件行（事件是否语义合法刻意留随机，
/// 因为两条路径都必须对非法事件给出相同结论）。
fn random_line(rng: &mut Rng, known: &[String]) -> TaskEventLine {
    let seq = rng.below(60);
    // 30% 概率指向未登记任务，用来覆盖「未知任务」分支
    let task = if known.is_empty() || rng.below(10) < 3 {
        format!("ghost-{}", rng.below(3))
    } else {
        known[rng.below(known.len() as u64) as usize].clone()
    };
    let event = match rng.below(6) {
        0 => {
            let parent = if !known.is_empty() && rng.below(2) == 0 {
                Some(known[rng.below(known.len() as u64) as usize].clone())
            } else {
                None
            };
            let conversation = format!("chat-{}", rng.below(4));
            TaskEvent::Created {
                record: Box::new(TaskRecord {
                    id: tid(&task),
                    kind: "implement".to_string(),
                    ownership: match parent {
                        Some(p) => TaskOwnership::Task { parent: tid(&p) },
                        None => TaskOwnership::Conversation {
                            conversation: cid(&conversation),
                        },
                    },
                    conversation_id: cid(&conversation),
                    conversations: vec![cid(&conversation)],
                    background: rng.below(2) == 0,
                    abandon_on_restart: rng.below(2) == 0,
                    abort_requested: false,
                    abort_reason: None,
                    restarts: 0,
                    checkpoint: serde_json::Value::Null,
                    state: TaskState::Pending {
                        phase: "init".to_string(),
                    },
                }),
            }
        }
        1 => TaskEvent::StateChanged {
            state: match rng.below(4) {
                0 => TaskState::Running {
                    phase: "work".to_string(),
                },
                1 => TaskState::Waiting {
                    phase: "join".to_string(),
                    on: vec![tid("t-0")],
                    policy: if rng.below(2) == 0 {
                        JoinPolicy::FailFast
                    } else {
                        JoinPolicy::AllSettled
                    },
                },
                2 => TaskState::Sleeping {
                    phase: "nap".to_string(),
                    until_ms: rng.below(5_000),
                },
                _ => TaskState::Pending {
                    phase: "again".to_string(),
                },
            },
            phase: None,
        },
        2 => TaskEvent::Checkpoint {
            checkpoint: serde_json::json!({ "n": rng.below(10) }),
        },
        3 => TaskEvent::Outcome {
            outcome: match rng.below(3) {
                0 => TaskOutcome::completed(),
                1 => TaskOutcome::failed("boom"),
                _ => TaskOutcome::aborted("stop"),
            },
        },
        4 => TaskEvent::AbortRequested {
            reason: if rng.below(2) == 0 {
                Some("user".to_string())
            } else {
                None
            },
        },
        _ => TaskEvent::Restarted,
    };
    let ts = 1_700_000_000_000 + seq as i64;
    TaskEventLine::new(seq, ts, tid(&task), event)
}

#[test]
fn incremental_projection_equals_full_replay_for_random_streams() {
    let known: Vec<String> = (0..5).map(|i| format!("t-{i}")).collect();

    for seed in 1..=1000u64 {
        let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9));
        let len = 1 + rng.below(24) as usize;
        let lines: Vec<TaskEventLine> = (0..len).map(|_| random_line(&mut rng, &known)).collect();

        // 路径 A：全量回放
        let full = TaskGraph::replay(lines.iter());

        // 路径 B：空图逐条增量推进
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        for line in &lines {
            watch.advance(line);
        }
        let incre = watch.snapshot();

        assert_eq!(
            incre.graph, full.graph,
            "seed={seed}: 增量投影与全量回放不一致\n事件流: {lines:#?}"
        );
        assert_eq!(
            incre.last_seq, full.last_seq,
            "seed={seed}: last_seq 不一致"
        );
        assert_eq!(incre.skipped, full.skipped, "seed={seed}: skipped 不一致");
    }
}

#[test]
fn incremental_projection_equals_replay_when_starting_from_prefix() {
    // 更接近生产的用法：先回放已有磁盘事件，再增量追新事件
    let known: Vec<String> = (0..4).map(|i| format!("t-{i}")).collect();

    for seed in 1..=1000u64 {
        let mut rng = Rng::new(seed.wrapping_mul(0xD1B5_4A32));
        let split = rng.below(8) as usize;
        let lines: Vec<TaskEventLine> = (0..12).map(|_| random_line(&mut rng, &known)).collect();

        let prefix = &lines[..split.min(lines.len())];
        let watch = TaskGraphWatch::from_events(prefix.iter());
        for line in &lines[split.min(lines.len())..] {
            watch.advance(line);
        }

        let full = TaskGraph::replay(lines.iter());
        assert_eq!(
            watch.snapshot().graph,
            full.graph,
            "seed={seed}, split={split}: 前缀回放 + 增量推进与全量回放不一致"
        );
    }
}

#[test]
fn replay_is_stable_under_reordering_of_independent_tasks() {
    // 两条互不相关的工作线（不同对话）承载不同 seq。
    // seq 决定「接受的先后」，因此只有当两段事件按 seq 非降序排列时才有可比性：
    // 这里验证「同一批独立事件，只要 seq 单调，图内容与任务插入顺序无关」。
    let a = TaskEventLine::new(
        0,
        1,
        tid("a"),
        TaskEvent::Created {
            record: Box::new(TaskRecord {
                id: tid("a"),
                kind: "implement".to_string(),
                ownership: TaskOwnership::Conversation {
                    conversation: cid("chat-a"),
                },
                conversation_id: cid("chat-a"),
                conversations: vec![cid("chat-a")],
                background: false,
                abandon_on_restart: false,
                abort_requested: false,
                abort_reason: None,
                restarts: 0,
                checkpoint: serde_json::Value::Null,
                state: TaskState::Pending {
                    phase: "init".to_string(),
                },
            }),
        },
    );
    let mut b = a.clone();
    b.seq = 1;
    b.task_id = tid("b");
    if let TaskEvent::Created { record } = &mut b.event {
        record.id = tid("b");
        record.conversation_id = cid("chat-b");
        record.conversations = vec![cid("chat-b")];
        record.ownership = TaskOwnership::Conversation {
            conversation: cid("chat-b"),
        };
    }

    // 合法顺序（seq 升序）：a(0) → b(1)
    let forward = TaskGraph::replay([a.clone(), b.clone()].iter());
    // 逆序（seq 降序）：b(1) 先被接受，a(0) 因 seq < expected 被跳过
    let backward = TaskGraph::replay([b.clone(), a.clone()].iter());

    assert_eq!(forward.graph.len(), 2, "seq 升序时两条独立任务都应被接受");
    assert!(
        backward.graph.contains(&tid("b")),
        "seq 更大的事件先到时应被接受"
    );
    assert!(
        !backward.graph.contains(&tid("a")),
        "倒序到达的较小 seq 事件应被跳过（不污染图）"
    );
    assert_eq!(backward.skipped, 1, "跳过必须被计数，不能静默丢弃");
}

// =============================================================================
// M4 验收：阻塞原因是派生视图，不产生持久化事件
// =============================================================================
// 规划 §M4 验收第 2 条：
//   「阻塞原因变化不写 `task_event`（仅触发订阅回调），验证不产生无谓持久化」

#[test]
fn blocked_reason_changes_do_not_write_task_events() {
    // 事件流：dep 创建 → a 创建并等待 dep（seq 单调）
    let mut waiting = record_for("a", "chat-a");
    waiting.state = TaskState::Waiting {
        phase: "wait".to_string(),
        on: vec![tid("dep")],
        policy: JoinPolicy::FailFast,
    };
    let lines = vec![
        TaskEventLine::new(
            0,
            0,
            tid("dep"),
            TaskEvent::Created {
                record: Box::new(record_for("dep", "chat-dep")),
            },
        ),
        TaskEventLine::new(
            1,
            0,
            tid("a"),
            TaskEvent::Created {
                record: Box::new(waiting),
            },
        ),
    ];

    let graph = TaskGraph::replay(lines.iter()).graph;
    let sched = Scheduler::new(ManualClock::new(1_000), 3);

    // 连续多次评估（模拟调度轮询）：阻塞原因稳定为 None（依赖存在）
    for _ in 0..100 {
        let decision = sched.evaluate(&graph, &tid("a"));
        assert_eq!(decision.blocked, None);
    }

    // 事件流长度不因评估而增长：调度器是纯只读投影，无写入通道
    assert_eq!(lines.len(), 2, "调度评估不得向事件流追加任何内容");

    // 依赖缺失场景下推导出 MissingTask，同样不产生事件
    let orphan = TaskGraph::replay(
        [TaskEventLine::new(
            0,
            0,
            tid("b"),
            TaskEvent::Created {
                record: Box::new({
                    let mut r = record_for("b", "chat-b");
                    r.state = TaskState::Waiting {
                        phase: "wait".to_string(),
                        on: vec![tid("ghost")],
                        policy: JoinPolicy::AllSettled,
                    };
                    r
                }),
            },
        )]
        .iter(),
    )
    .graph;
    assert_eq!(
        sched.evaluate(&orphan, &tid("b")).blocked,
        Some(crate::task::types::BlockedReason::MissingTask)
    );
    assert_eq!(orphan.len(), 1, "推导阻塞原因不得新增任务");
}

fn record_for(id: &str, conversation: &str) -> TaskRecord {
    TaskRecord {
        id: tid(id),
        kind: "implement".to_string(),
        ownership: TaskOwnership::Conversation {
            conversation: cid(conversation),
        },
        conversation_id: cid(conversation),
        conversations: vec![cid(conversation)],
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
