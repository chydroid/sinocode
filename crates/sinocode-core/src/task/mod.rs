// =============================================================================
// SinoCode Core - Task Graph 会话—任务映射
// =============================================================================
// 设计来源与阶段计划：`docs/plan-task-graph-conversation-mapping.md`
// （对照 Pi `durable/harness/task-graph.ts`，取设计不照搬代码）。
//
// 不变式（全模块遵守，见规划 §4.1）：
//   **任务状态只能通过一次原子持久化写入变更；任何内存视图都是该写入序列的
//     纯函数投影。**
// 在 SinoCode 中「原子写入」= 会话 JSONL 的 `task_event` 行单行追加 + fsync。
// 内存中的 `TaskGraph` 由回放事件流得到，启动时重建、运行中增量追加。
// 禁止任何「只改内存、稍后批量落盘」的路径。
//
// 分层实体（规划 §4.2）：
//   Session（现有 SessionStore 的一个会话）
//     └── Task（本模块：持久化任务记录，含 owner / checkpoint / state / outcome）
//           └── Conversation（会话内的命名对话，`root` 为保留值）
// =============================================================================

pub mod consume;
pub mod graph;
pub mod ids;
pub mod restart;
pub mod sched;
pub mod sink;
pub mod state;
pub mod types;
pub mod view;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_projection;

pub use consume::{TaskConsumeView, TaskGraphSummary, TaskLine};
pub use graph::{GraphError, ReplayOutcome, TaskGraph};
pub use ids::{ConversationId, TaskId, ROOT_CONVERSATION_ID};
pub use sink::{TaskEventHost, TaskEventSink};
pub use state::{JoinPolicy, TaskState};
pub use types::{
    BlockedReason, OutcomeStatus, TaskEvent, TaskEventLine, TaskOutcome, TaskOwnership, TaskRecord,
    TASK_EVENT_TYP,
};
pub use view::{TaskGraphSnapshot, TaskGraphWatch};
