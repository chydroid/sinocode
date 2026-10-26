// =============================================================================
// Task Graph - 记录与事件类型（规划 §5）
// =============================================================================

use serde::{Deserialize, Serialize};

use super::ids::{ConversationId, TaskId};
use super::state::{JoinPolicy, TaskState};

/// 会话 JSONL 中任务事件行的类型标记。
pub const TASK_EVENT_TYP: &str = "task_event";

/// 任务终态的结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    /// 正常完成
    #[default]
    Completed,
    /// 失败
    Failed,
    /// 被中止
    Aborted,
}

/// 任务终态结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutcome {
    pub status: OutcomeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl TaskOutcome {
    pub fn completed() -> Self {
        Self {
            status: OutcomeStatus::Completed,
            message: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            status: OutcomeStatus::Failed,
            message: Some(message.into()),
        }
    }

    pub fn aborted(message: impl Into<String>) -> Self {
        Self {
            status: OutcomeStatus::Aborted,
            message: Some(message.into()),
        }
    }
}

/// 任务归属：二选一，创建时强制（规划 §4.2 不变式 1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskOwnership {
    /// 由父任务创建
    Task { parent: TaskId },
    /// 由对话创建（conversation-owned）
    Conversation { conversation: ConversationId },
}

impl TaskOwnership {
    /// 归属者的人类可读描述，用于错误信息。
    pub fn describe(&self) -> String {
        match self {
            TaskOwnership::Task { parent } => format!("task:{parent}"),
            TaskOwnership::Conversation { conversation } => format!("conversation:{conversation}"),
        }
    }

    /// 若归属者是任务，返回其 ID。
    pub fn parent_task(&self) -> Option<&TaskId> {
        match self {
            TaskOwnership::Task { parent } => Some(parent),
            TaskOwnership::Conversation { .. } => None,
        }
    }
}

/// 任务的阻塞原因（与 Pi `BlockedReason` 同名同义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    /// 依赖的任务定义缺失
    MissingTask,
    /// 任务版本过旧
    TaskTooOld,
    /// 迁移失败（本项不实现迁移逻辑，仅保留原因码）
    MigrationFailed,
    /// 重启次数超限
    RestartLimit,
}

/// 持久化任务记录（由事件流回放得到，非独立落盘单元）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: TaskId,
    pub kind: String,
    pub ownership: TaskOwnership,
    /// 主对话
    pub conversation_id: ConversationId,
    /// 该任务拥有的全部对话（含主对话），按 ID 排序
    #[serde(default)]
    pub conversations: Vec<ConversationId>,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub abandon_on_restart: bool,
    #[serde(default)]
    pub abort_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<String>,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub checkpoint: serde_json::Value,
    pub state: TaskState,
}

/// 任务事件：持久化写入的唯一载体。
///
/// 每个变体对应一次原子追加；回放按 `seq` 单调应用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TaskEvent {
    /// 创建任务（携带完整初始记录）
    Created { record: Box<TaskRecord> },
    /// 状态变更
    StateChanged {
        state: TaskState,
        /// 阶段名冗余字段，便于审计时无需解析 state
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    /// checkpoint 变更
    Checkpoint { checkpoint: serde_json::Value },
    /// 产出终态 outcome（进入 `Completing` 或 `Terminal`）
    Outcome { outcome: TaskOutcome },
    /// 请求中止
    AbortRequested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 重启计数 +1
    Restarted,
}

/// JSONL 中新增的行类型：与既有 message 行同流、单调 seq。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEventLine {
    pub typ: String,
    pub seq: u64,
    pub ts: i64,
    pub task_id: TaskId,
    pub event: TaskEvent,
}

impl TaskEventLine {
    /// 构造一条任务事件行（`typ` 固定为 `task_event`）。
    pub fn new(seq: u64, ts: i64, task_id: TaskId, event: TaskEvent) -> Self {
        Self {
            typ: TASK_EVENT_TYP.to_string(),
            seq,
            ts,
            task_id,
            event,
        }
    }

    /// `typ` 是否为任务事件行。
    pub fn is_task_event(&self) -> bool {
        self.typ == TASK_EVENT_TYP
    }
}

/// 便捷构造：等待状态。
pub fn waiting_state(phase: impl Into<String>, on: Vec<TaskId>, policy: JoinPolicy) -> TaskState {
    TaskState::Waiting {
        phase: phase.into(),
        on,
        policy,
    }
}

/// 便捷构造：「会话主任务」的 `Created` 记录（A1 接线用，规划 M5）。
///
/// 一次 `AgentLoop::run()` 对应一个主任务（kind=`agent-run`）：
/// - 归属 root 对话。root 是保留值、永不被拥有（规划 §4.2 不变式 2），
///   故 `conversations` 列表**必须为空**（否则会触发「同一对话最多被
///   一个任务拥有」的归属校验失败）；
/// - 初始状态 `Running`（创建即在执行中，无 `Pending` 阶段——该任务
///   在事件边界被观察到时已开始）；
/// - 重启恢复语义由宿主决定（A1 默认 `abandon_on_restart=false`：
///   重启后主任务保留现状，不做级联放弃）。
pub fn new_agent_run_record(task_id: &str) -> Option<TaskRecord> {
    use super::ids::ConversationId;
    Some(TaskRecord {
        id: super::ids::TaskId::new(task_id)?,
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
        restarts: 0,
        checkpoint: serde_json::Value::Null,
        state: super::state::TaskState::Running {
            phase: "in-progress".to_string(),
        },
    })
}

/// 便捷构造：子任务（`run_subagents_parallel` 派发的单个子代理）的 `Created` 记录。
///
/// 层级语义（规划 §4.2）：
/// - `ownership = Task { parent }` —— 由父任务创建，回放时自动进 `children` 索引，
///   因此「父任务收尾前先等子任务排空」的 `Completing → Terminal` 逻辑自然生效；
/// - `conversation_id = "sub-<task_id>"` 且独占该对话（`conversations` 只有它一个）：
///   这就是 **per-conversation 粒度** —— 每个子任务拥有自己的命名对话，父任务
///   与兄弟任务互不重叠，`by_conversation` 索引可直接回答「这个子任务聊了什么」；
/// - 依赖非空 → 初始 `Waiting { on: depends_on, AllSettled }`：调度器会把它判为
///   「等依赖」，且 `evaluate` 能派生出 `MissingTask` 阻塞原因（依赖不在图里时）。
///   依赖为空 → 初始 `Running { phase: "dispatched" }`（派出即执行）。
///
/// `depends_on` 传的是**同批其它子任务的 ID**（派发侧按序号解析后映射成 ID）。
pub fn new_subagent_task_record(
    task_id: &str,
    parent: &str,
    description: &str,
    depends_on: &[String],
) -> Option<TaskRecord> {
    let id = super::ids::TaskId::new(task_id)?;
    let parent = super::ids::TaskId::new(parent)?;
    let conversation = ConversationId::new(format!("sub-{task_id}"))?;
    let mut on = Vec::with_capacity(depends_on.len());
    for dep in depends_on {
        on.push(super::ids::TaskId::new(dep.clone())?);
    }
    let state = if on.is_empty() {
        super::state::TaskState::Running {
            phase: "dispatched".to_string(),
        }
    } else {
        waiting_state("deps", on, JoinPolicy::AllSettled)
    };
    Some(TaskRecord {
        id,
        kind: "subagent".to_string(),
        ownership: TaskOwnership::Task { parent },
        conversation_id: conversation.clone(),
        conversations: vec![conversation],
        background: true,
        abandon_on_restart: true,
        abort_requested: false,
        abort_reason: None,
        restarts: 0,
        checkpoint: serde_json::json!({ "goal": truncate_task_goal(description) }),
        state,
    })
}

/// 把本次 run 的用户目标截断为适合写入 `Checkpoint` 的短文本。
///
/// 为什么需要截断：checkpoint 每次变更都是一次 JSONL 行追加 + fsync，
/// 直接把整条用户消息写进去会让事件行体积不可控（长粘贴、图片 base64）。
/// 600 字符足以表达目标意图，也与 `run_loop` 内 `task_goal` 的口径一致。
pub fn truncate_task_goal(goal: &str) -> String {
    const MAX_CHARS: usize = 600;
    let trimmed = goal.trim();
    if trimmed.chars().count() <= MAX_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(MAX_CHARS).collect();
    out.push('…');
    out
}
