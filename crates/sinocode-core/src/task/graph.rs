// =============================================================================
// Task Graph - 回放与派生索引（规划 §4.3 / M1 验收）
// =============================================================================
// 单一真相源是任务事件流；`TaskGraph` 是它的**纯函数投影**。
// 任何「只改内存」的路径都被本模块排除：所有变更都走 `apply_event`。

use std::collections::{BTreeMap, BTreeSet};

use super::ids::{ConversationId, TaskId, ROOT_CONVERSATION_ID};
use super::state::TaskState;
use super::types::{
    OutcomeStatus, TaskEvent, TaskEventLine, TaskOutcome, TaskRecord, TASK_EVENT_TYP,
};

/// 图操作错误。错误一律显式返回，不做静默修正（规划 M2 要求）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// 任务已存在
    DuplicateTask(String),
    /// 任务不存在
    UnknownTask(String),
    /// 归属不合法（owner 缺失 / root 被拥有 / 一个对话被两个任务拥有）
    InvalidOwnership(String),
    /// 状态迁移不合法
    InvalidTransition { from: String, to: String },
    /// `completing` 期间不接受 checkpoint 变更
    CompletingRejectsCheckpoint(String),
    /// 事件序号非单调
    NonMonotonicSeq { expected: u64, got: u64 },
    /// 事件行的 `task_id` 与记录不符
    TaskIdMismatch { expected: String, got: String },
    /// 行类型不是任务事件
    NotTaskEvent(String),
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::DuplicateTask(id) => write!(f, "任务已存在: {id}"),
            GraphError::UnknownTask(id) => write!(f, "任务不存在: {id}"),
            GraphError::InvalidOwnership(msg) => write!(f, "归属不合法: {msg}"),
            GraphError::InvalidTransition { from, to } => {
                write!(f, "非法状态迁移: {from} → {to}")
            }
            GraphError::CompletingRejectsCheckpoint(id) => {
                write!(f, "任务 {} 处于 completing，不接受 checkpoint 变更", id)
            }
            GraphError::NonMonotonicSeq { expected, got } => {
                write!(f, "事件序号非单调: 期望 {expected}，实际 {got}")
            }
            GraphError::TaskIdMismatch { expected, got } => {
                write!(f, "事件 task_id 不匹配: 记录为 {expected}，事件为 {got}")
            }
            GraphError::NotTaskEvent(typ) => write!(f, "非任务事件行: {typ}"),
        }
    }
}

impl std::error::Error for GraphError {}

/// 回放结果：图 + 被跳过的审计信息。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayOutcome {
    /// 图投影
    pub graph: TaskGraph,
    /// 被跳过的行数（截断尾行、重复 seq、未知任务等「可跳过」情形）
    pub skipped: usize,
    /// 已被接受的最后一条 seq
    pub last_seq: Option<u64>,
    /// 下一条可接受的最小 seq（与内部判序逻辑同义，供增量推进续接）
    pub expected_seq: u64,
}

/// 任务图投影。
///
/// 三个派生索引全部可从事件流重建（规划 §4.3）：
/// - `by_id`：主查询
/// - `by_conversation`：会话/对话 → 任务
/// - `children`：级联中止、`completing` 判定
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskGraph {
    tasks: BTreeMap<TaskId, TaskRecord>,
    by_conversation: BTreeMap<ConversationId, BTreeSet<TaskId>>,
    children: BTreeMap<TaskId, BTreeSet<TaskId>>,
}

impl TaskGraph {
    /// 空图。
    pub fn new() -> Self {
        Self::default()
    }

    /// 任务数量。
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// 是否为空图（老会话无 `task_event` 行时即为空）。
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// `by_id` 索引查询。
    pub fn get(&self, id: &TaskId) -> Option<&TaskRecord> {
        self.tasks.get(id)
    }

    /// 是否包含某任务。
    pub fn contains(&self, id: &TaskId) -> bool {
        self.tasks.contains_key(id)
    }

    /// 按 ID 排序的全部任务。
    pub fn tasks(&self) -> impl Iterator<Item = &TaskRecord> {
        self.tasks.values()
    }

    /// `by_conversation` 索引：「这个对话下有哪些任务」。
    pub fn tasks_in_conversation(&self, conversation: &ConversationId) -> Vec<&TaskRecord> {
        self.by_conversation
            .get(conversation)
            .map(|ids| ids.iter().filter_map(|id| self.tasks.get(id)).collect())
            .unwrap_or_default()
    }

    /// `children` 索引：直接子任务（按 ID 排序）。
    pub fn children_of(&self, id: &TaskId) -> Vec<&TaskRecord> {
        self.children
            .get(id)
            .map(|ids| ids.iter().filter_map(|tid| self.tasks.get(tid)).collect())
            .unwrap_or_default()
    }

    /// 该任务名下仍存活（非 `Terminal`）的子任务数。
    pub fn live_children(&self, id: &TaskId) -> usize {
        self.children
            .get(id)
            .map(|ids| {
                ids.iter()
                    .filter(|tid| {
                        self.tasks
                            .get(*tid)
                            .map(|r| r.state.is_live())
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// 归属该任务的全部任务 ID（含间接后代，按 ID 排序），用于级联中止。
    pub fn descendants(&self, id: &TaskId) -> Vec<TaskId> {
        let mut out: BTreeSet<TaskId> = BTreeSet::new();
        let mut stack = vec![id.clone()];
        while let Some(current) = stack.pop() {
            if let Some(kids) = self.children.get(&current) {
                for kid in kids {
                    if out.insert(kid.clone()) {
                        stack.push(kid.clone());
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// 应用一条事件行。
    pub fn apply_line(&mut self, line: &TaskEventLine) -> Result<(), GraphError> {
        if line.typ != TASK_EVENT_TYP {
            return Err(GraphError::NotTaskEvent(line.typ.clone()));
        }
        self.apply_event(&line.task_id, &line.event)
    }

    /// 应用一条事件（`task_id` 由事件行携带）。
    pub fn apply_event(&mut self, task_id: &TaskId, event: &TaskEvent) -> Result<(), GraphError> {
        match event {
            TaskEvent::Created { record } => {
                if record.id != *task_id {
                    return Err(GraphError::TaskIdMismatch {
                        expected: record.id.to_string(),
                        got: task_id.to_string(),
                    });
                }
                if self.tasks.contains_key(task_id) {
                    return Err(GraphError::DuplicateTask(task_id.to_string()));
                }
                self.validate_ownership(record)?;
                self.index_record(record);
                self.tasks
                    .insert(record.id.clone(), TaskRecord::clone(record));
                Ok(())
            }
            TaskEvent::StateChanged { state, .. } => {
                let record = self
                    .tasks
                    .get_mut(task_id)
                    .ok_or_else(|| GraphError::UnknownTask(task_id.to_string()))?;
                check_transition(&record.state, state)?;
                record.state = state.clone();
                Ok(())
            }
            TaskEvent::Checkpoint { checkpoint } => {
                let record = self
                    .tasks
                    .get_mut(task_id)
                    .ok_or_else(|| GraphError::UnknownTask(task_id.to_string()))?;
                if matches!(record.state, TaskState::Completing { .. }) {
                    return Err(GraphError::CompletingRejectsCheckpoint(task_id.to_string()));
                }
                record.checkpoint = checkpoint.clone();
                Ok(())
            }
            TaskEvent::Outcome { outcome } => {
                // 先算存活子任务数（只读借用），再进行可变借用
                let live_children = self.live_children(task_id);
                let record = self
                    .tasks
                    .get_mut(task_id)
                    .ok_or_else(|| GraphError::UnknownTask(task_id.to_string()))?;
                // 有存活子任务 → Completing；否则直接 Terminal
                let next = if live_children > 0 {
                    TaskState::Completing {
                        outcome_status: outcome.status,
                        message: outcome.message.clone(),
                    }
                } else {
                    TaskState::Terminal(outcome.clone())
                };
                check_transition(&record.state, &next)?;
                record.state = next;
                Ok(())
            }
            TaskEvent::AbortRequested { reason } => {
                let record = self
                    .tasks
                    .get_mut(task_id)
                    .ok_or_else(|| GraphError::UnknownTask(task_id.to_string()))?;
                record.abort_requested = true;
                if record.abort_reason.is_none() {
                    record.abort_reason = reason.clone();
                }
                Ok(())
            }
            TaskEvent::Restarted => {
                let record = self
                    .tasks
                    .get_mut(task_id)
                    .ok_or_else(|| GraphError::UnknownTask(task_id.to_string()))?;
                record.restarts = record.restarts.saturating_add(1);
                Ok(())
            }
        }
    }

    /// 子任务排空后把 `Completing` 收尾为 `Terminal`。
    ///
    /// 该收尾不是独立事件：它在下一轮调度观测到「子任务已全部终态」时，
    /// 追加一条 `StateChanged` 事件（保持「状态变更必落盘」的不变式）。
    pub fn settle_completing(&mut self, id: &TaskId) -> Result<Option<TaskState>, GraphError> {
        let record = self
            .tasks
            .get(id)
            .ok_or_else(|| GraphError::UnknownTask(id.to_string()))?;
        let (outcome_status, message) = match &record.state {
            TaskState::Completing {
                outcome_status,
                message,
            } => (*outcome_status, message.clone()),
            _ => return Ok(None),
        };
        if self.live_children(id) > 0 {
            return Ok(None);
        }
        Ok(Some(TaskState::Terminal(TaskOutcome {
            status: outcome_status,
            message,
        })))
    }

    /// 校验归属不变式（规划 §4.2 / M2）。
    fn validate_ownership(&self, record: &TaskRecord) -> Result<(), GraphError> {
        // 不变式 2：root 对话永不被拥有
        if record.conversation_id.is_root()
            && !matches!(
                record.ownership,
                super::types::TaskOwnership::Conversation { .. }
            )
        {
            return Err(GraphError::InvalidOwnership(format!(
                "任务 {} 不能拥有保留对话 {}",
                record.id, ROOT_CONVERSATION_ID
            )));
        }
        // 不变式 2：同一对话最多被一个任务拥有
        for conversation in &record.conversations {
            if let Some(ids) = self.by_conversation.get(conversation) {
                if let Some(other) = ids.iter().find(|tid| **tid != record.id) {
                    return Err(GraphError::InvalidOwnership(format!(
                        "对话 {} 已被任务 {} 拥有，不能再次分配给 {}",
                        conversation, other, record.id
                    )));
                }
            }
        }
        // 父任务必须已存在（否则 `children` 索引会指向悬空节点）
        if let Some(parent) = record.ownership.parent_task() {
            if !self.tasks.contains_key(parent) {
                return Err(GraphError::InvalidOwnership(format!(
                    "父任务 {} 不存在（子任务 {}）",
                    parent, record.id
                )));
            }
        }
        Ok(())
    }

    fn index_record(&mut self, record: &TaskRecord) {
        for conversation in &record.conversations {
            self.by_conversation
                .entry(conversation.clone())
                .or_default()
                .insert(record.id.clone());
        }
        if let Some(parent) = record.ownership.parent_task() {
            self.children
                .entry(parent.clone())
                .or_default()
                .insert(record.id.clone());
        }
    }

    /// 全量回放事件行（纯函数）。
    ///
    /// 容忍性策略（M1 验收要求）：
    /// - 末行截断/乱序/重复 seq 等**可跳过**情形只计数并跳过，不使整图失败；
    /// - 语义非法（重复创建、未知任务、非法迁移）同样跳过并计数——
    ///   已经落盘的历史事实不应让会话打不开。
    pub fn replay<'a, I>(lines: I) -> ReplayOutcome
    where
        I: IntoIterator<Item = &'a TaskEventLine>,
    {
        let mut outcome = ReplayOutcome::default();
        let mut expected_seq: u64 = 0;
        for line in lines {
            if line.typ != TASK_EVENT_TYP {
                outcome.skipped += 1;
                continue;
            }
            if line.seq < expected_seq {
                outcome.skipped += 1;
                continue;
            }
            expected_seq = line.seq.saturating_add(1);
            match outcome.graph.apply_line(line) {
                Ok(()) => outcome.last_seq = Some(line.seq),
                Err(_) => outcome.skipped += 1,
            }
        }
        outcome.expected_seq = expected_seq;
        outcome
    }
}

/// 状态迁移合法性检查（规划 M2）。
///
/// 允许的迁移：
/// - `Pending → Running | Waiting | Sleeping | Terminal`
/// - `Running → Waiting | Sleeping | Terminal`
/// - `Waiting → Running | Terminal`
/// - `Sleeping → Running | Terminal`
/// - `Completing → Terminal`（子任务排空）
/// - 同状态重入（阶段推进）始终允许
fn check_transition(from: &TaskState, to: &TaskState) -> Result<(), GraphError> {
    if from == to {
        return Ok(());
    }
    if matches!(from, TaskState::Terminal(_)) {
        return Err(GraphError::InvalidTransition {
            from: from.label().to_string(),
            to: to.label().to_string(),
        });
    }
    let allowed = match from {
        TaskState::Pending { .. } | TaskState::Running { .. } => matches!(
            to,
            TaskState::Running { .. }
                | TaskState::Waiting { .. }
                | TaskState::Sleeping { .. }
                | TaskState::Completing { .. }
                | TaskState::Terminal(_)
        ),
        TaskState::Waiting { .. } | TaskState::Sleeping { .. } => matches!(
            to,
            TaskState::Running { .. }
                | TaskState::Waiting { .. }
                | TaskState::Sleeping { .. }
                | TaskState::Completing { .. }
                | TaskState::Terminal(_)
        ),
        // `Completing → Completing` 允许更新 outcome_status/message：
        // 重启恢复把已产出 Completed 但仍在收尾的任务标记为 Aborted 时，
        // 需要覆盖状态；否则该事件会被判为非法迁移而静默跳过。
        TaskState::Completing { .. } => {
            matches!(to, TaskState::Terminal(_) | TaskState::Completing { .. })
        }
        TaskState::Terminal(_) => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(GraphError::InvalidTransition {
            from: from.label().to_string(),
            to: to.label().to_string(),
        })
    }
}

/// 便捷：由 `Completing` 的 outcome 状态构造终态。
pub fn terminal_from(status: OutcomeStatus, message: Option<String>) -> TaskState {
    TaskState::Terminal(TaskOutcome { status, message })
}
