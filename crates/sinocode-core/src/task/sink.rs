// =============================================================================
// Task Graph - 任务事件 sink（宿主侧装配，规划 §M5「对外暴露」）
// =============================================================================
// 设计来源：Pi `durable/harness/task-graph.ts`。Pi 的 `TaskGraphView` 组装在
// 持有 Storage 的 Harness 侧，宿主通过 `watchTaskGraph` 只读消费；agent 推理
// 循环本身不直接推进图，而是把「任务状态变更」推给持有存储句柄的一侧。
//
// SinoCode 对应物：
//   - `TaskEventSink`（本文件）：宿主实现的推进契约。AgentLoop 触发点只调
//     `allocate_task_id` / `emit_event`，不理解 seq 与事件行细节；
//   - `TaskEventHost`：持有 `SessionStore` + 当前会话 `TaskGraphWatch`，
//     等价 Pi `TaskGraphView` 的 commit 驱动推进（先 `append_task_event`
//     落盘，成功后推进本地 watch）；
//   - `AgentLoop::install_task_event_sink`（可选注入，默认 None 零开销）；
//   - 触发点：`run_loop.rs` 任务创建 / 正常收尾 / 失败收尾三处事件边界。
//
// 不变式（规划 §4.1）：seq 单调、先校验后落盘、视图只能是事件流的投影。
// 落盘失败只记日志并消耗该 seq（不回填）：回放/推进判据对 gap 安全
// （`replay` 与 `advance` 均只跳过「小于期望 seq」的行，gap 被接受）。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::ids::TaskId;
use super::restart::{plan_restart, RestartPolicy};
use super::types::{TaskEvent, TaskEventLine};
use super::view::TaskGraphWatch;

/// 任务事件推进契约（宿主实现，AgentLoop 注入）。
pub trait TaskEventSink: Send + Sync {
    /// 分配一个本会话内唯一的新任务 ID（同步、原子）。
    /// 宿主未安装装配器时返回 `None`，触发点静默跳过（零开销）。
    fn allocate_task_id(&self) -> Option<String>;

    /// 发射一条任务事件：宿主侧分配 seq、异步落盘并推进本地视图。
    /// 返回是否成功接受（seq 已分配且落盘任务已启动）。
    fn emit_event(&self, task_id: &str, event: &TaskEvent) -> bool;
}

/// 宿主侧装配器：持有 `SessionStore` + 当前会话 `TaskGraphWatch`。
///
/// 等价 Pi `TaskGraphView` 的生命周期语义：
/// - `open` ≈ Pi `#build`（首次从已加载会话数据回放构建视图）；
/// - `emit_event` ≈ Pi commit 流驱动（落盘成功即推进观察者）；
/// - drop ≈ Pi `subscribeClose`（观察者计数归零 → 视图卸载）。
///
/// 任务 ID 形如 `task-<n>`，起点由 open 时已回放图中的既有任务推导，
/// 重启后继续单调，不产生 ID 冲突。
pub struct TaskEventHost {
    /// 共享状态（后台写者持 `Arc`，见 `HostShared`）
    shared: Arc<HostShared>,
    /// 任务 ID 计数器（同步分配）
    next_task_no: Mutex<u32>,
}

/// 宿主共享状态（`Arc` 供后台写者任务持有）。
///
/// # 为什么需要单写者队列
/// `emit_event` 是同步契约，落盘必须异步。此前每个事件各自 `tokio::spawn` 一个
/// 落盘任务：同一任务的连续事件、以及**并发子任务**的事件会竞争到达
/// `append_task_event`，而该函数在写锁内校验「seq 必须大于已接受的最后一条」。
/// 后到的低 seq 事件因此被拒（`skipped` 增长），图上丢失状态迁移——子任务树
/// 并发派发后尤其明显。
/// 现在改为：`emit_event` 只把事件按 seq 顺序压入队列，由**唯一**的后台写者
/// 顺序落盘；队列空才退出（退出与入队之间用 `writer_active` 双向复查，无丢唤醒）。
struct HostShared {
    store: Arc<crate::session_store::SessionStore>,
    session_id: String,
    watch: TaskGraphWatch,
    /// 期望的下一个 seq（同步分配；落盘失败也消耗，见模块头注释）
    next_seq: Mutex<u64>,
    /// 待落盘事件队列（按 seq 顺序，单写者消费）
    pending: Mutex<VecDeque<TaskEventLine>>,
    /// 后台写者是否在跑（保证队列只有一个消费者）
    writer_active: AtomicBool,
}

impl HostShared {
    /// 分配 seq 并把事件压入队列；返回入队的行（非法 ID / 锁中毒返回 `None`）。
    fn enqueue(&self, task_id: &str, event: &TaskEvent) -> Option<TaskEventLine> {
        let id = TaskId::new(task_id)?;
        // seq 分配与入队必须在同一个临界区内完成：若先分配 seq、释放锁后再入队，
        // 并发调用方可能以相反顺序入队，导致单写者按 seq 递减落盘，
        // 后到的高 seq 会先写、低 seq 被 `append_task_event` 拒绝并永久丢失。
        let mut queue = self.pending.lock().ok()?;
        let seq = {
            let mut guard = self.next_seq.lock().ok()?;
            let seq = *guard;
            *guard = seq.saturating_add(1);
            seq
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let line = TaskEventLine::new(seq, ts, id, event.clone());
        queue.push_back(line.clone());
        Some(line)
    }

    /// 确保后台写者在跑（幂等；已激活则直接返回）。
    fn ensure_writer(self: &Arc<Self>) {
        if self.writer_active.swap(true, Ordering::SeqCst) {
            return;
        }
        let shared = Arc::clone(self);
        tokio::spawn(async move { shared.drain().await });
    }

    /// 单写者循环：按 seq 顺序落盘并推进视图；队列空则退出。
    async fn drain(self: Arc<Self>) {
        loop {
            let next = match self.pending.lock() {
                Ok(mut queue) => queue.pop_front(),
                Err(_) => None,
            };
            let Some(line) = next else {
                // 队列空：先退出激活态，再复查一次——`enqueue` 可能在两者之间
                // 刚压入事件、看到 active=true 而不再唤醒写者。
                self.writer_active.store(false, Ordering::SeqCst);
                let has_more = self
                    .pending
                    .lock()
                    .map(|queue| !queue.is_empty())
                    .unwrap_or(false);
                if !has_more {
                    return;
                }
                if !self.writer_active.swap(true, Ordering::SeqCst) {
                    continue;
                }
                return; // 已有别的写者接管
            };
            match self
                .store
                .append_task_event(&self.session_id, line.clone())
                .await
            {
                Ok(_) => {
                    // 与全量回放同一判据推进（M3 验收）
                    let _ = self.watch.try_advance(&line).is_ok();
                    self.settle_parents().await;
                }
                Err(e) => {
                    tracing::warn!("任务事件落盘失败（本次推进跳过）: {e}");
                }
            }
        }
    }

    /// 子任务全部终态后，把父任务由 `Completing` 收尾为 `Terminal`。
    ///
    /// 这是子任务树的**收尾闭环**：`Outcome` 事件在「名下有存活子任务」时只会
    /// 进入 `Completing`（防止级联中止误杀），真正转 `Terminal` 还需一次显式
    /// `StateChanged`。此前只有会话重开（`apply_restart_policy`）会做这件事，
    /// 运行中的父任务会永远停在 `completing`——面板上看就是「已完成却一直不结束」。
    async fn settle_parents(&self) {
        let mut graph = self.watch.snapshot().graph;
        let candidates: Vec<TaskId> = graph.tasks().map(|r| r.id.clone()).collect();
        for id in candidates {
            let Ok(Some(state)) = graph.settle_completing(&id) else {
                continue;
            };
            let Some(line) =
                self.enqueue(id.as_str(), &TaskEvent::StateChanged { state, phase: None })
            else {
                continue;
            };
            // 本地投影同步推进：多级父任务链（父的父）也能在同一轮收尾
            let _ = graph.apply_line(&line);
        }
    }
}

impl std::fmt::Debug for TaskEventHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskEventHost")
            .field("session_id", &self.shared.session_id)
            .finish_non_exhaustive()
    }
}

impl TaskEventHost {
    /// 由已加载的会话数据构建宿主装配器（等价 Pi `TaskGraphView` 的 `#build`）。
    pub async fn open(
        store: Arc<crate::session_store::SessionStore>,
        session_id: &str,
    ) -> Result<Self, crate::CoreError> {
        // 会话文件可能尚不存在（TUI/CLI 启动期不再预落盘空文件，首个任务事件/
        // 显式 /save 落盘时才创建）。文件缺失时以空骨架构建视图，不报错，
        // 使任务图仍能正常接线；文件存在但损坏仍按既有逻辑返回错误。
        let data = match store.load_existing(session_id).await {
            Ok(Some(d)) => d,
            Ok(None) => crate::session_store::SessionData::empty(session_id),
            Err(e) => return Err(e),
        };
        let replayed = data.task_graph();
        let watch = TaskGraphWatch::observe(replayed.clone());
        // 任务 ID 起点：既有图中最大的 `task-<n>` 编号 + 1（重启续接，避免冲突）
        let mut max_no: u32 = 0;
        for record in replayed.graph.tasks() {
            if let Some(n) = record
                .id
                .as_str()
                .strip_prefix("task-")
                .and_then(|rest| rest.parse::<u32>().ok())
            {
                max_no = max_no.max(n);
            }
        }
        let host = Self {
            shared: Arc::new(HostShared {
                store,
                session_id: session_id.to_string(),
                next_seq: Mutex::new(replayed.expected_seq),
                pending: Mutex::new(VecDeque::new()),
                writer_active: AtomicBool::new(false),
                watch,
            }),
            next_task_no: Mutex::new(max_no.saturating_add(1)),
        };
        // 会话重开 = 重启恢复的生产接线点（见 `apply_restart_policy`）。
        host.apply_restart_policy(&replayed).await;
        Ok(host)
    }

    /// 会话重开时的重启恢复（规划 §M5 第 1、2 条的生产接线点）。
    ///
    /// 此前 `plan_restart` 只有测试可达：会话重开后，图里的存活任务既没有被
    /// 中止（`abandon_on_restart`），也没有被计入重启次数——重启上限
    /// （`RestartLimit` 阻塞）因此永远不触发，重启策略等于没接。
    /// 这里把推导结果真正落盘（事件流仍是唯一事实源）：
    /// - 策略命中的任务：`AbortRequested` + `Outcome(Aborted)`（级联到后代）；
    /// - 仍可运行的任务：一条 `Restarted`（重启次数 +1，让上限能被真正耗尽）；
    /// - 父任务在子任务全部终态后：由 `Completing` 收尾为 `Terminal`。
    ///
    /// 落盘失败只记日志：一次写失败不该把整个会话打开流程拖垮。
    async fn apply_restart_policy(&self, replayed: &super::graph::ReplayOutcome) {
        if replayed.graph.is_empty() {
            return;
        }
        let now_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let plan = plan_restart(
            &replayed.graph,
            replayed.expected_seq,
            now_ts,
            &RestartPolicy::default(),
        );
        // 本地投影：按落盘顺序推进，用于推导后续状态（父任务收尾）。
        let mut graph = replayed.graph.clone();
        let mut next_seq = replayed.expected_seq;

        // 中止类事件：plan 内已按「父先于子」分配好 seq
        for line in plan.events {
            next_seq = line.seq.saturating_add(1);
            if self.persist_restart_line(line.clone()).await {
                let _ = graph.apply_line(&line);
            }
        }
        // 仍可运行的任务：计一次重启（重启预算随之递减）
        for id in &plan.resumed {
            let line = TaskEventLine::new(next_seq, now_ts, id.clone(), TaskEvent::Restarted);
            next_seq = next_seq.saturating_add(1);
            if self.persist_restart_line(line.clone()).await {
                let _ = graph.apply_line(&line);
            }
        }
        // 收尾：子任务已全部终态的父任务由 `Completing` 落为 `Terminal`
        let candidates: Vec<TaskId> = graph.tasks().map(|r| r.id.clone()).collect();
        for id in candidates {
            let Ok(Some(state)) = graph.settle_completing(&id) else {
                continue;
            };
            let line = TaskEventLine::new(
                next_seq,
                now_ts,
                id.clone(),
                TaskEvent::StateChanged { state, phase: None },
            );
            next_seq = next_seq.saturating_add(1);
            if self.persist_restart_line(line.clone()).await {
                let _ = graph.apply_line(&line);
            }
        }
        if let Ok(mut guard) = self.shared.next_seq.lock() {
            *guard = next_seq;
        }
    }

    /// 落盘一条重启恢复事件并推进本地视图（落盘成功才算数）。
    /// 返回是否落盘成功：失败时调用方的本地投影不得推进，否则会与磁盘分叉。
    async fn persist_restart_line(&self, line: TaskEventLine) -> bool {
        match self
            .shared
            .store
            .append_task_event(&self.shared.session_id, line.clone())
            .await
        {
            Ok(_) => {
                let _ = self.shared.watch.try_advance(&line).is_ok();
                true
            }
            Err(e) => {
                tracing::warn!("重启恢复事件落盘失败（本次恢复跳过）: {e}");
                false
            }
        }
    }

    /// 当前 watch 句柄（宿主只读消费，等价 Pi `watchTaskGraph`）。
    pub fn watch(&self) -> &TaskGraphWatch {
        &self.shared.watch
    }

    /// 消费端 façade（规划「M5 对外暴露」→ 消费入口）：
    /// 只读、无状态派生；阻塞原因由 `Scheduler` 现算，不写任何 `task_event`。
    pub fn consumption(&self) -> super::consume::TaskConsumeView {
        super::consume::TaskConsumeView::from_watch(self.shared.watch.clone())
    }

    /// 会话关闭：宿主显式调用或随 `TaskEventHost` 析构，
    /// 观察者计数归零 → 视图卸载（等价 Pi `subscribeClose` 统一 `end`）。
    pub fn close(self) {}
}

impl TaskEventSink for TaskEventHost {
    fn allocate_task_id(&self) -> Option<String> {
        let mut guard = self.next_task_no.lock().ok()?;
        let id = TaskId::new(format!("task-{}", *guard))?;
        *guard = guard.saturating_add(1);
        Some(id.as_str().to_string())
    }

    fn emit_event(&self, task_id: &str, event: &TaskEvent) -> bool {
        if TaskId::new(task_id).is_none() {
            tracing::warn!("任务事件被丢弃：非法任务 ID {task_id:?}");
            return false;
        }
        if self.shared.enqueue(task_id, event).is_none() {
            return false;
        }
        // 主循环触发点是同步契约；落盘交给唯一的后台写者顺序执行，
        // 不阻塞 agent 主流程（规划 §4.1：持久化故障不得污染内存视图）。
        self.shared.ensure_writer();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionStatus;
    use crate::session_store::{SessionData, SessionStore};

    fn empty_session(id: &str) -> SessionData {
        SessionData {
            id: id.to_string(),
            title: Some("任务图宿主端到端".to_string()),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            status: SessionStatus::WaitingForUser,
            config: crate::session::SessionConfig::default(),
            messages: Vec::new(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
            project_root: None,
            message_feedback: Vec::new(),
        }
    }

    /// 等待异步落盘任务把事件推进到视图（最长约 2s）。
    async fn wait_lines(
        consume: &crate::task::consume::TaskConsumeView,
        pred: impl Fn(&[crate::task::TaskLine]) -> bool,
    ) -> Vec<crate::task::TaskLine> {
        for _ in 0..400 {
            let lines = consume.lines();
            if pred(&lines) {
                return lines;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        consume.lines()
    }

    /// 生产→消费全链路：宿主 `emit_event` 落盘后，TUI/GUI 面板读到的
    /// `TaskConsumeView` 必须能看到该任务并随之更新。
    /// 这是「TUI/GUI 都能正常使用任务图」所依赖的唯一路径。
    #[tokio::test]
    async fn host_emit_reaches_consumption_view() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        store.save_data(&empty_session("tui-e2e")).await.unwrap();

        let host = TaskEventHost::open(Arc::new(store), "tui-e2e")
            .await
            .unwrap();
        let consume = host.consumption();

        // 1) 初始为空图
        assert_eq!(consume.summary().total, 0);
        assert!(consume
            .render(Some("tui-e2e"))
            .contains("（本会话暂无任务）"));

        // 2) 分配 ID + 发 Created（等价 run_agent_loop 循环入口）
        let task_id = host.allocate_task_id().expect("宿主必须能分配任务 ID");
        assert_eq!(task_id, "task-1", "首任务编号从 task-1 开始");
        let record = crate::task::types::new_agent_run_record(&task_id).unwrap();
        assert!(host.emit_event(
            &task_id,
            &TaskEvent::Created {
                record: Box::new(record)
            }
        ));

        // 3) 消费视图出现该任务，且处于 Running
        let lines = wait_lines(&consume, |l| !l.is_empty()).await;
        assert_eq!(lines.len(), 1, "Created 必须投影到消费视图");
        assert_eq!(lines[0].record.id.as_str(), "task-1");
        assert!(
            matches!(
                lines[0].record.state,
                crate::task::TaskState::Running { .. }
            ),
            "Created 初始状态应为 Running，实际 {:?}",
            lines[0].record.state
        );

        // 4) 发 completed Outcome（等价正常收尾边界）→ 视图转 Terminal
        assert!(host.emit_event(
            &task_id,
            &TaskEvent::Outcome {
                outcome: crate::task::TaskOutcome::completed(),
            }
        ));
        let lines = wait_lines(&consume, |l| {
            l.first()
                .map(|x| matches!(x.record.state, crate::task::TaskState::Terminal(_)))
                .unwrap_or(false)
        })
        .await;
        assert!(
            matches!(lines[0].record.state, crate::task::TaskState::Terminal(_)),
            "Outcome(completed) 必须让任务转 Terminal，实际 {:?}",
            lines[0].record.state
        );
        assert_eq!(consume.summary().terminal, 1);
    }

    /// 事件必须真正落盘：重新 `open` 一个新宿主（模拟重启/另一个前端）时，
    /// 之前的任务从会话数据回放可见，且任务编号继续单调。
    #[tokio::test]
    async fn task_events_survive_reopen_and_ids_keep_increasing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));
        store
            .save_data(&empty_session("tui-restart"))
            .await
            .unwrap();

        {
            let host = TaskEventHost::open(store.clone(), "tui-restart")
                .await
                .unwrap();
            let first = host.allocate_task_id().unwrap();
            let record = crate::task::types::new_agent_run_record(&first).unwrap();
            assert!(host.emit_event(
                &first,
                &TaskEvent::Created {
                    record: Box::new(record)
                }
            ));
            // 等落盘完成（视图推进即代表 append 成功）
            let consume = host.consumption();
            wait_lines(&consume, |l| !l.is_empty()).await;
            host.close();
        }

        // 重新打开：回放得到既有任务，ID 起点续接
        let reopened = TaskEventHost::open(store, "tui-restart").await.unwrap();
        let consume = reopened.consumption();
        assert_eq!(
            consume.summary().total,
            1,
            "重启后必须从会话数据回放出已存在的任务"
        );
        assert_eq!(
            reopened.allocate_task_id().unwrap(),
            "task-2",
            "重启后任务编号必须续接，不冲突"
        );
    }

    /// 重启恢复的生产接线：会话重开时，存活任务必须被计入一次重启
    /// （`Restarted`）。此前 `plan_restart` 只有测试可达，重启上限
    /// （`RestartLimit` 阻塞）因此永远不触发。
    #[tokio::test]
    async fn reopen_of_a_live_task_records_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));
        store
            .save_data(&empty_session("restart-budget"))
            .await
            .unwrap();

        {
            let host = TaskEventHost::open(store.clone(), "restart-budget")
                .await
                .unwrap();
            let task_id = host.allocate_task_id().unwrap();
            let record = crate::task::types::new_agent_run_record(&task_id).unwrap();
            assert!(host.emit_event(
                &task_id,
                &TaskEvent::Created {
                    record: Box::new(record)
                }
            ));
            let consume = host.consumption();
            wait_lines(&consume, |l| !l.is_empty()).await;
            host.close();
        }

        // 重开：宿主按重启策略推导并落盘
        let reopened = TaskEventHost::open(store.clone(), "restart-budget")
            .await
            .unwrap();
        let lines = reopened.consumption().lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].record.restarts, 1,
            "重开必须给存活任务记一次重启，否则重启上限永不触发"
        );
    }

    /// 重启恢复的生产接线：命中 `abandon_on_restart` 的任务在会话重开时
    /// 必须被中止并落终态（此前该策略在生产路径上从不生效）。
    #[tokio::test]
    async fn reopen_of_an_abandon_on_restart_task_aborts_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));
        store
            .save_data(&empty_session("restart-abandon"))
            .await
            .unwrap();

        {
            let host = TaskEventHost::open(store.clone(), "restart-abandon")
                .await
                .unwrap();
            let task_id = host.allocate_task_id().unwrap();
            let mut record = crate::task::types::new_agent_run_record(&task_id).unwrap();
            record.abandon_on_restart = true;
            assert!(host.emit_event(
                &task_id,
                &TaskEvent::Created {
                    record: Box::new(record)
                }
            ));
            let consume = host.consumption();
            wait_lines(&consume, |l| !l.is_empty()).await;
            host.close();
        }

        let reopened = TaskEventHost::open(store.clone(), "restart-abandon")
            .await
            .unwrap();
        let lines = reopened.consumption().lines();
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].record.abort_requested,
            "命中 abandon_on_restart 的任务必须被标记中止"
        );
        match &lines[0].record.state {
            crate::task::TaskState::Terminal(outcome) => assert_eq!(
                outcome.status,
                crate::task::OutcomeStatus::Aborted,
                "中止的任务必须以 Aborted 收口"
            ),
            other => panic!("中止后必须落终态，实际 {other:?}"),
        }
    }
}
