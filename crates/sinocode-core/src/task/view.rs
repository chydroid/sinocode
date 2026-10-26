// =============================================================================
// Task Graph - 图投影与 watch（规划 §2.4 / §M3）
// =============================================================================
// 设计要点（对照 Pi `task-graph.ts:79-105`）：
// - 视图**不是轮询**出来的，而是由事件流驱动；
// - 首次观察时在回放结果上构建，最后一个观察者离开时卸载；
// - 之后每追加一行事件就增量推进一次（`advance`），同时推送新快照给订阅者
//   （`subscribe()` 返回 `tokio::sync::watch::Receiver`，规划 §M3 验收第 3 条）；
// - 视图永远等价于「把已接受的事件全量重放」——这是本模块唯一的不变式。
//
// 卸载语义用 `Arc` 引用计数实现：外部只持有 `TaskGraphWatch`，
// 内部 `TaskGraphViewState` 由 `Arc` 共享；`watch_count()` 归零即视为卸载。
// 订阅通道（`notifier`）与视图同寿命，视图卸载后 sender 被丢弃，
// 消费者的 `Receiver::changed()` 立即返回 `Err(Closed)`。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use super::graph::{GraphError, ReplayOutcome, TaskGraph};
use super::ids::{ConversationId, TaskId};
use super::types::{TaskEventLine, TaskRecord, TASK_EVENT_TYP};

/// 增量流订阅接收端（规划 §M3 验收第 3 条：`watch() -> 增量流`）。
///
/// - 初始值 = 订阅时刻的当前快照；
/// - 每次成功 `advance` / `try_advance` 推送一个新快照（单槽通道，旧快照被覆盖，
///   消费者永远读到最新投影，无背压——与 pull 模型一致的设计取舍）；
/// - 视图卸载（所有 `TaskGraphWatch` 句柄 drop）后 sender 被丢弃，
///   `Receiver::changed()` 立即返回 `Err(Closed)`，消费者据此优雅退出循环。

/// 视图状态：图 + 已接受事件流的尾部信息。
///
/// 不使用 `tokio::sync::watch`，因为消费者（TUI/GUI/CLI）只需**拉取最新投影**，
/// 不需要逐条背压；用 `Arc` 共享 + 版本号已足够，且无额外依赖（规划 §7「不引入新依赖」）。
#[derive(Debug)]
struct ViewState {
    /// 当前投影
    graph: TaskGraph,
    /// 已接受的最后一条 seq
    last_seq: Option<u64>,
    /// 下一条可接受的最小 seq（与 `replay` 的 `expected_seq` 同义；语义非法也前移）
    expected_seq: u64,
    /// 被跳过的事件行数（截断/重复/非法）
    skipped: usize,
    /// 版本号：每次成功推进 +1，消费者据此判断是否需要重绘
    version: u64,
}

/// 会话内任务图视图句柄。
///
/// 克隆只增加引用计数，不复制图；最后一个句柄 drop 时视图卸载。
#[derive(Debug)]
pub struct TaskGraphWatch {
    state: Arc<StdMutex<ViewState>>,
    /// 观察者计数（含本句柄自身）
    observers: Arc<AtomicUsize>,
    /// 增量流推送（send 非阻塞；视图卸载随本 Arc 析构）
    notifier: Arc<tokio::sync::watch::Sender<TaskGraphSnapshot>>,
}

impl Clone for TaskGraphWatch {
    fn clone(&self) -> Self {
        self.observers.fetch_add(1, Ordering::SeqCst);
        Self {
            state: Arc::clone(&self.state),
            observers: Arc::clone(&self.observers),
            notifier: Arc::clone(&self.notifier),
        }
    }
}

impl Drop for TaskGraphWatch {
    fn drop(&mut self) {
        // 归零即「最后一个观察者离开」，视图随之卸载（Arc 析构）
        self.observers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 视图快照（消费者读到的只读拷贝）。
#[derive(Debug, Clone, PartialEq)]
pub struct TaskGraphSnapshot {
    pub graph: TaskGraph,
    pub last_seq: Option<u64>,
    pub skipped: usize,
    pub version: u64,
}

impl TaskGraphWatch {
    /// 首次观察：在回放结果上构建视图（规划 §M3 第 1 条）。
    pub fn observe(outcome: ReplayOutcome) -> Self {
        Self::from_parts(
            outcome.graph,
            outcome.last_seq,
            outcome.expected_seq,
            outcome.skipped,
        )
    }

    /// 由事件流直接构建（便捷入口，等价于 `observe(TaskGraph::replay(..))`）。
    pub fn from_events<'a, I>(lines: I) -> Self
    where
        I: IntoIterator<Item = &'a TaskEventLine>,
    {
        Self::observe(TaskGraph::replay(lines))
    }

    fn from_parts(
        graph: TaskGraph,
        last_seq: Option<u64>,
        expected_seq: u64,
        skipped: usize,
    ) -> Self {
        let state = Arc::new(StdMutex::new(ViewState {
            graph: graph.clone(),
            last_seq,
            // 直接继承回放结果的 `expected_seq`，与 `TaskGraph::replay` 同一判据；
            // 这样「前缀回放 + 增量推进」与「一次全量回放」的结果恒等。
            expected_seq,
            skipped,
            version: 0,
        }));
        // 初始值 = 当前快照（订阅者拿到即最新）
        let initial = TaskGraphSnapshot {
            graph: graph.clone(),
            last_seq,
            skipped,
            version: 0,
        };
        Self {
            state,
            observers: Arc::new(AtomicUsize::new(1)),
            notifier: Arc::new(tokio::sync::watch::channel(initial).0),
        }
    }

    /// 当前观察者数量（1 = 仅持有者自己；0 = 已卸载）。
    pub fn watch_count(&self) -> usize {
        self.observers.load(Ordering::SeqCst)
    }

    /// 视图是否仍被观察（引用计数 > 0）。
    pub fn is_attached(&self) -> bool {
        self.watch_count() > 0
    }

    /// 当前版本号。
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    /// 已接受的最后一条 `seq`。
    pub fn last_seq(&self) -> Option<u64> {
        self.lock().last_seq
    }

    /// 当前投影的只读快照。
    pub fn snapshot(&self) -> TaskGraphSnapshot {
        let state = self.lock();
        TaskGraphSnapshot {
            graph: state.graph.clone(),
            last_seq: state.last_seq,
            skipped: state.skipped,
            version: state.version,
        }
    }

    /// 只读查询：按 ID。
    pub fn get(&self, id: &TaskId) -> Option<TaskRecord> {
        self.lock().graph.get(id).cloned()
    }

    /// 只读查询：按对话（规划 §M3 第 2 条 `by_conversation`）。
    pub fn tasks_in_conversation(&self, conversation: &ConversationId) -> Vec<TaskRecord> {
        self.lock()
            .graph
            .tasks_in_conversation(conversation)
            .into_iter()
            .cloned()
            .collect()
    }

    /// 只读查询：子任务（规划 §M3 第 2 条 `children`）。
    pub fn children_of(&self, id: &TaskId) -> Vec<TaskRecord> {
        self.lock()
            .graph
            .children_of(id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// 增量推进：追加一行事件并立即反映到投影（规划 §M3 第 1 条）。
    ///
    /// 语义与 `TaskGraph::replay` 对同一条事件的处理完全一致：
    /// - `seq` 非单调 → 跳过并计数，版本不变（返回 `Ok(false)`）；
    /// - 语义非法（重复创建/未知任务/非法迁移）→ 同样跳过并计数；
    /// - 成功 → `last_seq` 前移、版本 +1（返回 `Ok(true)`）。
    ///
    /// 唯一构造合法性的差异：`replay` 整段调用时错误被吞掉，这里同样吞掉，
    /// 以保证「增量投影 == 全量回放」恒等。
    pub fn advance(&self, line: &TaskEventLine) -> bool {
        let mut state = self.lock();
        // 与 `TaskGraph::replay` 逐条对齐（M3 验收：增量投影 == 全量回放）：
        // 1. 先按「期望 seq」判序，被接受（不论语义成败）就前移期望值；
        // 2. 再交给 `apply_line` 做语义校验。
        // 期望值单独存放，不能用「最后成功事件 seq」代替——replay 在语义非法时
        // 同样推进 expected_seq，否则后续合法事件会被误判为乱序。
        if line.seq < state.expected_seq {
            state.skipped += 1;
            return false;
        }
        state.expected_seq = line.seq.saturating_add(1);
        if line.typ != TASK_EVENT_TYP {
            state.skipped += 1;
            return false;
        }
        match state.graph.apply_line(line) {
            Ok(()) => {
                state.last_seq = Some(line.seq);
                state.version = state.version.saturating_add(1);
                let snap = TaskGraphSnapshot {
                    graph: state.graph.clone(),
                    last_seq: state.last_seq,
                    skipped: state.skipped,
                    version: state.version,
                };
                self.notifier.send_replace(snap);
                true
            }
            Err(_) => {
                state.skipped += 1;
                false
            }
        }
    }

    /// 增量推进并返回错误（供需要区分失败原因的调用方使用）。
    pub fn try_advance(&self, line: &TaskEventLine) -> Result<bool, GraphError> {
        let mut state = self.lock();
        if line.seq < state.expected_seq {
            state.skipped += 1;
            return Ok(false);
        }
        state.expected_seq = line.seq.saturating_add(1);
        if line.typ != TASK_EVENT_TYP {
            state.skipped += 1;
            return Err(GraphError::NotTaskEvent(line.typ.clone()));
        }
        match state.graph.apply_line(line) {
            Ok(()) => {
                state.last_seq = Some(line.seq);
                state.version = state.version.saturating_add(1);
                let snap = TaskGraphSnapshot {
                    graph: state.graph.clone(),
                    last_seq: state.last_seq,
                    skipped: state.skipped,
                    version: state.version,
                };
                self.notifier.send_replace(snap);
                Ok(true)
            }
            Err(e) => {
                state.skipped += 1;
                Err(e)
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ViewState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 订阅增量流（规划 §M3 验收第 3 条 `watch() -> 增量流`）。
    ///
    /// - 初始值 = 订阅时刻的当前快照；
    /// - 每次成功 `advance` / `try_advance` 推送一个新快照；
    /// - 视图卸载（最后一个句柄 drop）后 sender 被丢弃，
    ///   `Receiver::changed()` 立即返回 `Err(Closed)`，消费者据此退出。
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<TaskGraphSnapshot> {
        self.notifier.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::ids::ROOT_CONVERSATION_ID;
    use crate::task::state::{JoinPolicy, TaskState};
    use crate::task::types::{TaskEvent, TaskOutcome, TaskOwnership};

    fn tid(name: &str) -> TaskId {
        TaskId::new(name).unwrap()
    }

    fn cid(name: &str) -> ConversationId {
        ConversationId::new(name).unwrap()
    }

    fn record(id: &str, parent: Option<&str>, conversation: &str) -> TaskRecord {
        TaskRecord {
            id: tid(id),
            kind: "implement".to_string(),
            ownership: match parent {
                Some(p) => TaskOwnership::Task { parent: tid(p) },
                None => TaskOwnership::Conversation {
                    conversation: cid(conversation),
                },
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

    fn created(seq: u64, rec: TaskRecord) -> TaskEventLine {
        let id = rec.id.clone();
        TaskEventLine::new(
            seq,
            1_700_000_000_000 + seq as i64,
            id,
            TaskEvent::Created {
                record: Box::new(rec),
            },
        )
    }

    fn running(seq: u64, id: &str) -> TaskEventLine {
        TaskEventLine::new(
            seq,
            1_700_000_000_000 + seq as i64,
            tid(id),
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "work".to_string(),
                },
                phase: Some("work".to_string()),
            },
        )
    }

    // ---------------------------------------------------------------
    // 构建与只读查询
    // ---------------------------------------------------------------

    #[test]
    fn observe_builds_from_replay_result() {
        let lines = vec![
            created(0, record("a", None, "chat-a")),
            created(1, record("b", Some("a"), "chat-b")),
        ];
        let watch = TaskGraphWatch::from_events(lines.iter());

        assert_eq!(watch.snapshot().graph.len(), 2);
        assert_eq!(watch.last_seq(), Some(1));
        assert_eq!(watch.version(), 0, "构建不是推进，版本从 0 开始");

        let in_a = watch.tasks_in_conversation(&cid("chat-a"));
        assert_eq!(in_a.len(), 1);
        assert_eq!(in_a[0].id, tid("a"));

        let kids = watch.children_of(&tid("a"));
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].id, tid("b"));
    }

    #[test]
    fn empty_stream_yields_empty_view() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        assert!(watch.snapshot().graph.is_empty());
        assert_eq!(watch.last_seq(), None);
        assert_eq!(watch.watch_count(), 1);
    }

    // ---------------------------------------------------------------
    // 增量推进
    // ---------------------------------------------------------------

    #[test]
    fn advance_updates_projection_and_version() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        assert!(watch.advance(&created(0, record("a", None, "chat-a"))));
        assert_eq!(watch.version(), 1);
        assert_eq!(watch.last_seq(), Some(0));

        assert!(watch.advance(&running(1, "a")));
        assert_eq!(watch.version(), 2);
        assert_eq!(
            watch.get(&tid("a")).unwrap().state,
            TaskState::Running {
                phase: "work".to_string()
            }
        );
    }

    #[test]
    fn advance_rejects_stale_seq_without_touching_projection() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        assert!(watch.advance(&created(0, record("a", None, "chat-a"))));
        let before = watch.snapshot();

        // seq 重复 → 跳过
        assert!(!watch.advance(&running(0, "a")));
        assert_eq!(watch.snapshot().version, before.version);
        assert_eq!(watch.snapshot().skipped, 1);
    }

    #[test]
    fn advance_skips_semantically_invalid_event_but_advances_seq() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        // 未知任务 → 跳过
        assert!(!watch.advance(&running(0, "ghost")));
        assert_eq!(watch.snapshot().skipped, 1);
        // 与全量回放一致：非法事件不会阻塞后续 seq
        assert!(watch.advance(&created(1, record("a", None, "chat-a"))));
        assert_eq!(watch.last_seq(), Some(1));
    }

    // ---------------------------------------------------------------
    // 观察者计数 / 卸载（规划 §M3 验收第 2 条）
    // ---------------------------------------------------------------

    #[test]
    fn clone_increments_and_drop_decrements_watch_count() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        assert_eq!(watch.watch_count(), 1);

        let second = watch.clone();
        assert_eq!(watch.watch_count(), 2);
        assert_eq!(second.watch_count(), 2);

        drop(second);
        assert_eq!(watch.watch_count(), 1);
        assert!(watch.is_attached());
    }

    #[test]
    fn view_unloads_when_last_observer_leaves() {
        let events = vec![created(0, record("a", None, "chat-a"))];
        let weak = {
            let watch = TaskGraphWatch::from_events(events.iter());
            let holder = watch.clone();
            let weak = Arc::downgrade(&watch.state);
            drop(holder);
            // 仍有一个观察者，视图必须存活
            assert!(weak.upgrade().is_some());
            weak
        };
        // 最后一个句柄已离开 → 内部状态被释放
        assert!(
            weak.upgrade().is_none(),
            "观察者全部离开后视图必须卸载，不得残留"
        );
    }

    #[test]
    fn root_conversation_reserved_constant_is_reachable() {
        assert_eq!(ROOT_CONVERSATION_ID, "root");
        let rec = TaskRecord {
            conversations: vec![cid("chat-a")],
            ..record("a", None, "chat-a")
        };
        let watch = TaskGraphWatch::from_events([created(0, rec)].iter());
        assert_eq!(watch.tasks_in_conversation(&cid("chat-a")).len(), 1);
        assert!(watch
            .tasks_in_conversation(&ConversationId::root())
            .is_empty());
        let _ = JoinPolicy::FailFast;
        let _ = TaskOutcome::completed();
    }

    // ---------------------------------------------------------------
    // 增量流订阅（规划 §M3 验收第 3 条：`watch() -> 增量流`）
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn subscribe_receives_snapshot_on_advance() {
        let watch = TaskGraphWatch::from_events(std::iter::empty());
        let mut rx = watch.subscribe();

        // 初始值 = 当前快照（空图）
        let snap = rx.borrow_and_update();
        assert!(snap.graph.is_empty());
        assert_eq!(snap.version, 0);
        drop(snap);
        assert!(rx.has_changed().is_ok_and(|c| !c), "未推进前无变更");

        watch.advance(&created(0, record("a", None, "chat-a")));
        assert!(
            rx.has_changed().is_ok_and(|c| c),
            "成功 advance 应推送新快照"
        );
        let snap = rx.borrow_and_update();
        assert_eq!(snap.graph.len(), 1);
        assert_eq!(snap.version, 1);
        assert_eq!(snap.last_seq, Some(0));
        drop(snap);
        assert!(rx.has_changed().is_ok_and(|c| !c), "读过后标记消费");

        watch.advance(&running(1, "a"));
        assert!(rx.has_changed().is_ok_and(|c| c));
        assert_eq!(rx.borrow_and_update().graph.len(), 1);
    }

    #[tokio::test]
    async fn subscribe_initial_value_is_current_snapshot() {
        let lines = vec![
            created(0, record("a", None, "chat-a")),
            created(1, record("b", Some("a"), "chat-b")),
        ];
        let watch = TaskGraphWatch::from_events(lines.iter());
        let mut rx = watch.subscribe();
        let snap = rx.borrow_and_update();
        assert_eq!(snap.graph.len(), 2, "订阅时刻的快照应包含已构建的事件");
        assert_eq!(snap.last_seq, Some(1));
    }

    #[tokio::test]
    async fn subscribe_stops_after_view_unloads() {
        let mut rx = {
            let watch = TaskGraphWatch::from_events(std::iter::empty());
            let rx = watch.subscribe();
            rx
            // watch drop → 视图卸载，sender 被丢弃
        };
        // 所有 sender 已 drop：`changed()` 立即返回 `Err(Closed)`，消费者据此退出循环
        assert!(
            rx.changed().await.is_err(),
            "sender 全部 drop 后 changed() 应报 Closed"
        );
        let _ = rx.borrow_and_update();
    }
}
