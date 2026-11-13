// =============================================================================
// Task Graph - 消费端 façade（规划「M5 对外暴露」→ 消费侧施工）
// =============================================================================
// 设计来源：Pi `durable/harness/task-graph.ts` 的消费端形态。Pi 的
// `TaskGraphView.watch(context)` 给出 `TaskGraphWatch` 句柄，宿主（UI/CLI）
// 读 `TaskGraphNode { id, kind, state, blocked?, ... }` 展示；阻塞原因由
// `blocked(record)` 无状态纯函数现算、订阅驱动重推，**不写 task_event**。
//
// SinoCode 对应物（本模块）：
//   - `TaskConsumeView`：包 `TaskGraphWatch` + `Scheduler<SystemClock>`，
//     提供只读查询（`summary` / `lines`）与文本渲染（`render`）；
//   - 阻塞原因是**派生视图**（M4 约束）：每次调用现算，零副作用，
//     绝不追加事件；
//   - `TaskEventHost::consumption()` 是宿主入口（等价 Pi `watchTaskGraph`
//     的消费侧）。
//
// 与生产侧（`sink.rs`）的分工：sink 写、consume 读，互不感知。

use super::graph::TaskGraph;
use super::sched::{Scheduler, SystemClock};
use super::state::TaskState;
use super::types::{BlockedReason, TaskRecord};
use super::view::TaskGraphWatch;

/// 单任务消费行：记录 + 派生阻塞原因。
#[derive(Debug, Clone, PartialEq)]
pub struct TaskLine {
    /// 任务记录（只读拷贝）
    pub record: TaskRecord,
    /// 派生阻塞原因（`None` = 当前未被阻塞）
    pub blocked: Option<BlockedReason>,
}

/// 图摘要：状态分布 + 派生阻塞任务数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TaskGraphSummary {
    /// 任务总数
    pub total: usize,
    pub pending: usize,
    pub running: usize,
    pub waiting: usize,
    pub sleeping: usize,
    pub completing: usize,
    pub terminal: usize,
    /// 处于阻塞（缺依赖 / 重启超限等）的任务数
    pub blocked: usize,
}

/// 消费端 façade：只读、无状态派生，不写任何 `task_event`。
///
/// 克隆会随 `TaskGraphWatch` 增加观察者计数（见 `view` 模块语义）。
#[derive(Debug, Clone)]
pub struct TaskConsumeView {
    watch: TaskGraphWatch,
    restart_limit: u32,
}

impl TaskConsumeView {
    /// 由 watch 句柄构建（`restart_limit` 取调度器默认值）。
    pub fn from_watch(watch: TaskGraphWatch) -> Self {
        Self {
            watch,
            restart_limit: Scheduler::<SystemClock>::DEFAULT_RESTART_LIMIT,
        }
    }

    /// 指定重启次数上限（阻塞原因推导用）。
    pub fn with_restart_limit(mut self, limit: u32) -> Self {
        self.restart_limit = limit;
        self
    }

    /// 底层 watch 句柄（宿主可继续 `advance` / 二次包装）。
    pub fn watch(&self) -> &TaskGraphWatch {
        &self.watch
    }

    /// 订阅增量流（规划 §M3 验收第 3 条；转发 `watch.subscribe()`）。
    ///
    /// 初始值 = 当前快照；宿主每次成功推进推新快照；视图卸载后
    /// `Receiver::changed()` 报 `Closed`，消费者据此退出循环。
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<super::view::TaskGraphSnapshot> {
        self.watch.subscribe()
    }

    fn scheduler(&self) -> Scheduler<SystemClock> {
        Scheduler::new(SystemClock, self.restart_limit)
    }

    /// 当前投影的只读拷贝（每次调用取最新快照）。
    pub fn graph(&self) -> TaskGraph {
        self.watch.snapshot().graph
    }

    /// 状态分布摘要 + 派生阻塞任务数。
    pub fn summary(&self) -> TaskGraphSummary {
        let graph = self.graph();
        let sched = self.scheduler();
        let mut s = TaskGraphSummary {
            total: graph.len(),
            ..Default::default()
        };
        for record in graph.tasks() {
            s.state_of(&record.state);
            if sched.evaluate(&graph, &record.id).blocked.is_some() {
                s.blocked += 1;
            }
        }
        s
    }

    /// 全部任务行（按任务 ID 排序，确定性输出），含派生阻塞原因。
    pub fn lines(&self) -> Vec<TaskLine> {
        let graph = self.graph();
        let sched = self.scheduler();
        graph
            .tasks()
            .map(|record| {
                let decision = sched.evaluate(&graph, &record.id);
                TaskLine {
                    record: record.clone(),
                    blocked: decision.blocked,
                }
            })
            .collect()
    }

    /// 整图文本渲染（CLI/TUI 展示用；确定性输出，不读时钟墙外信息）。
    pub fn render(&self, session_id: Option<&str>) -> String {
        let snap = self.watch.snapshot();
        let lines = self.lines();
        let s = self.summary();
        let last_seq = snap
            .last_seq
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into());
        let header = match session_id {
            Some(id) => format!(
                "任务图（会话 {id}）：{} 个任务 · last_seq {} · skipped {}\n",
                lines.len(),
                last_seq,
                snap.skipped,
            ),
            None => format!(
                "任务图：{} 个任务 · last_seq {} · skipped {}\n",
                lines.len(),
                last_seq,
                snap.skipped,
            ),
        };
        let mut out = String::new();
        out.push_str(&header);
        out.push_str(&format!(
            "状态: pending {} / running {} / waiting {} / sleeping {} / completing {} / terminal {}\n",
            s.pending, s.running, s.waiting, s.sleeping, s.completing, s.terminal,
        ));
        if lines.is_empty() {
            out.push_str("（本会话暂无任务）\n");
            return out;
        }
        for line in &lines {
            out.push_str(&format_line(line));
        }
        out
    }
}

impl TaskGraphSummary {
    /// 按 `TaskState` 分桶计数（`self` 上调用，见 `summary` 实现）。
    pub(crate) fn state_of(&mut self, state: &TaskState) {
        match state {
            TaskState::Pending { .. } => self.pending += 1,
            TaskState::Running { .. } => self.running += 1,
            TaskState::Waiting { .. } => self.waiting += 1,
            TaskState::Sleeping { .. } => self.sleeping += 1,
            TaskState::Completing { .. } => self.completing += 1,
            TaskState::Terminal(_) => self.terminal += 1,
        }
    }
}

/// 单行渲染：`- <id> [<kind>] <state>(<phase>) [waiting/sleeping 细节] [flags]`。
///
/// 子任务（`ownership = Task { parent }`）以两空格缩进 + `parent=` 标注，
/// 使文本面板能直接看出「谁是谁的子任务」，不必再去查归属索引。
fn format_line(line: &TaskLine) -> String {
    let r = &line.record;
    let parent = r.ownership.parent_task();
    let mut s = String::new();
    if parent.is_some() {
        s.push_str("  ");
    }
    s.push_str(&format!("- {} [{}] {}", r.id, r.kind, r.state.label()));
    if let Some(parent) = parent {
        s.push_str(&format!(" parent={parent}"));
    }
    if let Some(phase) = r.state.phase() {
        s.push_str(&format!("({phase})"));
    }
    if let TaskState::Waiting { ref on, policy, .. } = r.state {
        let deps = on
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        s.push_str(&format!(" on=[{deps}] {}", policy_label(policy)));
    }
    if let TaskState::Sleeping { until_ms, .. } = r.state {
        s.push_str(&format!(" until={until_ms}"));
    }
    if r.background {
        s.push_str(" bg");
    }
    if r.abort_requested {
        s.push_str(" abort-requested");
    }
    if r.restarts > 0 {
        s.push_str(&format!(" restarts={}", r.restarts));
    }
    if let Some(reason) = line.blocked {
        s.push_str(&format!(" blocked={}", reason_label(reason)));
    }
    s.push('\n');
    s
}

/// 聚合策略名（与 serde `snake_case` 同口径）。
fn policy_label(policy: super::state::JoinPolicy) -> &'static str {
    match policy {
        super::state::JoinPolicy::FailFast => "fail_fast",
        super::state::JoinPolicy::AllSettled => "all_settled",
    }
}

/// 阻塞原因名（与 serde `snake_case` 同口径，对齐 Pi 四种原因码）。
fn reason_label(reason: BlockedReason) -> &'static str {
    match reason {
        BlockedReason::MissingTask => "missing_task",
        BlockedReason::TaskTooOld => "task_too_old",
        BlockedReason::MigrationFailed => "migration_failed",
        BlockedReason::RestartLimit => "restart_limit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::ids::{ConversationId, TaskId};
    use crate::task::state::JoinPolicy;
    use crate::task::types::{TaskEvent, TaskEventLine, TaskOwnership};
    use crate::task::view::TaskGraphWatch;

    /// 构造一条任务事件行。
    fn line(seq: u64, id: &str, state: TaskState, restarts: u32) -> TaskEventLine {
        TaskEventLine::new(
            seq,
            0,
            TaskId::new(id).unwrap(),
            TaskEvent::Created {
                record: Box::new(TaskRecord {
                    id: TaskId::new(id).unwrap(),
                    kind: "agent-run".to_string(),
                    ownership: TaskOwnership::Conversation {
                        conversation: ConversationId::root(),
                    },
                    conversation_id: ConversationId::root(),
                    conversations: Vec::new(),
                    background: false,
                    abandon_on_restart: false,
                    abort_requested: false,
                    abort_reason: None,
                    restarts,
                    checkpoint: serde_json::Value::Null,
                    state,
                }),
            },
        )
    }

    fn running(_id: &str) -> TaskState {
        TaskState::Running {
            phase: "in-progress".to_string(),
        }
    }

    fn waiting_on(_id: &str, on: &[&str]) -> TaskState {
        TaskState::Waiting {
            phase: "work".to_string(),
            on: on.iter().map(|s| TaskId::new(*s).unwrap()).collect(),
            policy: JoinPolicy::AllSettled,
        }
    }

    #[test]
    fn empty_graph_render_shows_no_tasks() {
        let lines: Vec<TaskEventLine> = Vec::new();
        let watch = TaskGraphWatch::from_events(lines.iter());
        let view = TaskConsumeView::from_watch(watch);
        let text = view.render(Some("sess-1"));
        assert!(text.contains("（本会话暂无任务）"), "got: {text}");
        assert!(text.contains("会话 sess-1"), "got: {text}");
        assert_eq!(view.summary().total, 0);
    }

    #[test]
    fn summary_counts_each_state() {
        let lines = vec![
            line(0, "task-1", running("task-1"), 0),
            line(1, "task-2", waiting_on("task-2", &["task-1"]), 0),
            line(
                2,
                "task-3",
                TaskState::Pending {
                    phase: "todo".to_string(),
                },
                0,
            ),
            line(3, "task-4", running("task-4"), 0),
        ];
        let view = TaskConsumeView::from_watch(TaskGraphWatch::from_events(lines.iter()));
        let s = view.summary();
        assert_eq!(s.total, 4);
        assert_eq!(s.running, 2);
        assert_eq!(s.waiting, 1);
        assert_eq!(s.pending, 1);
        assert_eq!(s.terminal, 0);
    }

    #[test]
    fn waiting_on_missing_task_derives_missing_task_block() {
        // task-2 等待 task-9（图中不存在）→ 派生 MissingTask，且不写事件
        let lines = vec![line(0, "task-2", waiting_on("task-2", &["task-9"]), 0)];
        let watch = TaskGraphWatch::from_events(lines.iter());
        let view = TaskConsumeView::from_watch(watch.clone());
        let ls = view.lines();
        assert_eq!(
            ls[0].blocked,
            Some(BlockedReason::MissingTask),
            "missing dep must derive MissingTask"
        );
        assert_eq!(view.summary().blocked, 1);
        // 无副作用：快照版本未变（没有任何推进发生）
        let v0 = watch.snapshot().version;
        let _ = view.lines();
        assert_eq!(watch.snapshot().version, v0, "consume must not advance");
    }

    #[test]
    fn restarts_over_limit_derives_restart_limit_block() {
        let lines = vec![line(
            0,
            "task-1",
            running("task-1"),
            9, // 远超默认 limit 3
        )];
        let view = TaskConsumeView::from_watch(TaskGraphWatch::from_events(lines.iter()));
        let ls = view.lines();
        assert_eq!(
            ls[0].blocked,
            Some(BlockedReason::RestartLimit),
            "restarts > limit must derive RestartLimit"
        );
    }

    #[tokio::test]
    async fn consume_view_subscribe_forwards_snapshots() {
        let lines = vec![line(0, "task-1", running("task-1"), 0)];
        let watch = TaskGraphWatch::from_events(lines.iter());
        let view = TaskConsumeView::from_watch(watch.clone());
        let mut rx = view.subscribe();

        // 初始值 = 订阅时刻快照（task-1 已存在）
        let snap = rx.borrow_and_update();
        assert_eq!(snap.graph.len(), 1);
        assert_eq!(snap.version, 0);
        drop(snap);

        // 宿主推进（advance 成功）→ 订阅者收到新快照
        watch.advance(&line(1, "task-2", running("task-2"), 0));
        assert!(rx.has_changed().is_ok_and(|c| c), "成功推进应推送新快照");
        let snap = rx.borrow_and_update();
        assert_eq!(snap.graph.len(), 2);
        assert_eq!(snap.version, 1);
    }

    #[test]
    fn render_is_deterministic() {
        let lines = vec![
            line(0, "task-1", running("task-1"), 0),
            line(1, "task-2", waiting_on("task-2", &["task-1"]), 0),
        ];
        let watch = TaskGraphWatch::from_events(lines.iter());
        let view = TaskConsumeView::from_watch(watch);
        let a = view.render(Some("s"));
        let b = view.render(Some("s"));
        assert_eq!(a, b, "same input must render identically");
        assert!(a.contains("task-1"), "got: {a}");
        assert!(a.contains("task-2"), "got: {a}");
        assert!(a.contains("on=[task-1]"), "got: {a}");
        assert!(a.contains("all_settled"), "got: {a}");
    }
}
