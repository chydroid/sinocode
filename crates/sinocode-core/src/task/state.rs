// =============================================================================
// Task Graph - 状态机与聚合策略（规划 §2.2 / §4.2 / §5）
// =============================================================================

use serde::{Deserialize, Serialize};

use super::ids::TaskId;
use super::types::{OutcomeStatus, TaskOutcome};

/// 等待多个任务时的聚合策略（照抄 Pi 语义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    /// 任一被等待任务失败 → 立即中止兄弟任务
    #[default]
    FailFast,
    /// 等全部被等待任务进入终态
    AllSettled,
}

/// 任务状态机。
///
/// 与 Pi `TaskGraphState` 一一对应，另加一个显式 `Terminal`：
/// Pi 把「已产出终态但子任务未排空」建模为 `completing`，本文保留同名语义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TaskState {
    /// 已创建、尚未开始
    Pending { phase: String },
    /// 正在执行
    Running { phase: String },
    /// 等待依赖任务
    Waiting {
        phase: String,
        on: Vec<TaskId>,
        policy: JoinPolicy,
    },
    /// 定时休眠（Harness 时钟毫秒）
    Sleeping { phase: String, until_ms: u64 },
    /// 终态 outcome 已写，但名下普通子任务尚未排空。
    ///
    /// 该分离是防止级联中止误杀的关键：`completing` 的任务**自身**已结束，
    /// 不再接受 checkpoint 变更，但不参与调度。
    ///
    /// 保留 `message`：子任务排空后收尾成 `Terminal` 时需要把失败原因一并带过去，
    /// 否则有存活子任务的失败/中止任务在最终视图里会丢失 message。
    Completing {
        outcome_status: OutcomeStatus,
        message: Option<String>,
    },
    /// 真正结束（子任务已排空）
    Terminal(TaskOutcome),
}

impl TaskState {
    /// 是否为 `LIVE_STATUSES` 之一（Pi `task-graph.ts:72` 同名口径）。
    ///
    /// 注意 `Completing` 也算 live——它名下可能仍有存活子任务，
    /// 中止级联需要继续向下传播。
    pub fn is_live(&self) -> bool {
        !matches!(self, TaskState::Terminal(_))
    }

    /// 是否参与调度（Pi `RunnableTaskRecord`：只有四种非 `completing` 状态）。
    pub fn is_runnable(&self) -> bool {
        matches!(
            self,
            TaskState::Pending { .. }
                | TaskState::Running { .. }
                | TaskState::Waiting { .. }
                | TaskState::Sleeping { .. }
        )
    }

    /// 是否已产出终态 outcome（`Completing` 与 `Terminal` 均为 true）。
    pub fn has_outcome(&self) -> bool {
        matches!(self, TaskState::Completing { .. } | TaskState::Terminal(_))
    }

    /// 阶段名（仅前四种状态有；`Completing` / `Terminal` 返回 `None`）。
    pub fn phase(&self) -> Option<&str> {
        match self {
            TaskState::Pending { phase }
            | TaskState::Running { phase }
            | TaskState::Waiting { phase, .. }
            | TaskState::Sleeping { phase, .. } => Some(phase),
            TaskState::Completing { .. } | TaskState::Terminal(_) => None,
        }
    }

    /// 状态名，用于日志与 UI 展示。
    pub fn label(&self) -> &'static str {
        match self {
            TaskState::Pending { .. } => "pending",
            TaskState::Running { .. } => "running",
            TaskState::Waiting { .. } => "waiting",
            TaskState::Sleeping { .. } => "sleeping",
            TaskState::Completing { .. } => "completing",
            TaskState::Terminal(_) => "terminal",
        }
    }

    /// 若为 `Terminal`，取出其 outcome。
    pub fn outcome(&self) -> Option<&TaskOutcome> {
        match self {
            TaskState::Terminal(outcome) => Some(outcome),
            _ => None,
        }
    }
}

impl Default for TaskState {
    fn default() -> Self {
        TaskState::Pending {
            phase: String::new(),
        }
    }
}
