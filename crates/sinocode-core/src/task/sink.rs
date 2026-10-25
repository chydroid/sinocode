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

use std::sync::{Arc, Mutex};

use super::ids::{ConversationId, TaskId};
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
    store: Arc<crate::session_store::SessionStore>,
    session_id: String,
    watch: TaskGraphWatch,
    /// 期望的下一个 seq（同步分配；落盘失败也消耗，见模块头注释）
    next_seq: Mutex<u64>,
    /// 任务 ID 计数器（同步分配）
    next_task_no: Mutex<u32>,
}

impl std::fmt::Debug for TaskEventHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskEventHost")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl TaskEventHost {
    /// 由已加载的会话数据构建宿主装配器（等价 Pi `TaskGraphView` 的 `#build`）。
    pub async fn open(
        store: Arc<crate::session_store::SessionStore>,
        session_id: &str,
    ) -> Result<Self, crate::CoreError> {
        let data = store.load(session_id).await?;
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
        Ok(Self {
            store,
            session_id: session_id.to_string(),
            next_seq: Mutex::new(replayed.expected_seq),
            next_task_no: Mutex::new(max_no.saturating_add(1)),
            watch,
        })
    }

    /// 当前 watch 句柄（宿主只读消费，等价 Pi `watchTaskGraph`）。
    pub fn watch(&self) -> &TaskGraphWatch {
        &self.watch
    }

    /// 消费端 façade（规划「M5 对外暴露」→ 消费入口）：
    /// 只读、无状态派生；阻塞原因由 `Scheduler` 现算，不写任何 `task_event`。
    pub fn consumption(&self) -> super::consume::TaskConsumeView {
        super::consume::TaskConsumeView::from_watch(self.watch.clone())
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
        let Some(id) = TaskId::new(task_id) else {
            tracing::warn!("任务事件被丢弃：非法任务 ID {task_id:?}");
            return false;
        };
        let seq = {
            let mut guard = match self.next_seq.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            let seq = *guard;
            *guard = seq.saturating_add(1);
            seq
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let line = TaskEventLine::new(seq, ts, id, event.clone());

        let store = self.store.clone();
        let session_id = self.session_id.clone();
        let watch = self.watch.clone();
        // 主循环触发点是同步契约；落盘走独立任务，失败仅记日志，
        // 不阻塞 agent 主流程（规划 §4.1：持久化故障不得污染内存视图）。
        tokio::spawn(async move {
            match store.append_task_event(&session_id, line.clone()).await {
                Ok(_outcome) => {
                    // 与全量回放同一判据推进（M3 验收）；重复/非法已被
                    // `append_task_event` 预先拒绝，这里正常路径恒成功。
                    let _ = watch.try_advance(&line).is_ok();
                }
                Err(e) => {
                    tracing::warn!("任务事件落盘失败（本次推进跳过）: {e}");
                }
            }
        });
        true
    }
}

/// 供 AgentLoop 触发点构造事件用的便捷构造（规划 §4.2 归属不变式）。
impl TaskEventHost {
    /// 构造「会话主任务」的 `Created` 记录：root 对话任务（root 永不被拥有，
    /// 故 `conversations` 为空列表）。
    pub fn created_record(task_id: &str) -> Option<super::types::TaskRecord> {
        Some(super::types::TaskRecord {
            id: TaskId::new(task_id)?,
            kind: "agent-run".to_string(),
            ownership: super::types::TaskOwnership::Conversation {
                conversation: ConversationId::root(),
            },
            conversation_id: ConversationId::root(),
            conversations: Vec::new(),
            background: false,
            abandon_on_restart: false,
            abort_requested: false,
            abort_reason: None,
            restarts: 0,
            checkpoint: serde_json::Value::Null,
            state: super::state::TaskState::Running {
                phase: "in-progress".to_string(),
            },
        })
    }
}
