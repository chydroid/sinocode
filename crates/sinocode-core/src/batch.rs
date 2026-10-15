// =============================================================================
// SinoCode Core - Batch 批量处理
// =============================================================================
// 借鉴 jcode `jcode-batch-types`：
// - 批量工具调用的进度追踪
// - 子调用状态管理
// - 并行执行协调
//
// 批量处理允许 Agent 将多个独立操作打包为单个工具调用，
// 后端并行执行，前端实时显示进度。
// =============================================================================

use serde::{Deserialize, Serialize};

// =============================================================================
// 批量子调用状态
// =============================================================================

/// 批量子调用状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BatchSubcallState {
    /// 执行中
    Running,
    /// 成功完成
    Succeeded,
    /// 执行失败
    Failed,
    /// 已取消
    Cancelled,
}

impl std::fmt::Display for BatchSubcallState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => write!(f, "执行中"),
            Self::Succeeded => write!(f, "成功"),
            Self::Failed => write!(f, "失败"),
            Self::Cancelled => write!(f, "已取消"),
        }
    }
}

// =============================================================================
// 批量子调用进度
// =============================================================================

/// 批量子调用进度
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSubcallProgress {
    /// 子调用索引
    pub index: usize,
    /// 工具名称
    pub tool_name: String,
    /// 工具调用 ID
    pub tool_call_id: String,
    /// 执行状态
    pub state: BatchSubcallState,
    /// 输出（成功时）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// 错误信息（失败时）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 执行耗时（毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

// =============================================================================
// 批量进度
// =============================================================================

/// 批量处理进度
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchProgress {
    /// 会话 ID
    pub session_id: String,
    /// 父批量调用 ID
    pub tool_call_id: String,
    /// 总子调用数
    pub total: usize,
    /// 已完成数（成功 + 失败）
    pub completed: usize,
    /// 成功数
    pub succeeded: usize,
    /// 失败数
    pub failed: usize,
    /// 最近完成的子调用名称
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_completed: Option<String>,
    /// 当前运行中的子调用
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running: Vec<String>,
    /// 全部子调用状态（有序）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subcalls: Vec<BatchSubcallProgress>,
    /// 批量操作开始时间
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// 是否全部完成
    #[serde(default)]
    pub is_finished: bool,
}

impl BatchProgress {
    /// 创建新的批量进度
    pub fn new(
        session_id: impl Into<String>,
        tool_call_id: impl Into<String>,
        total: usize,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            tool_call_id: tool_call_id.into(),
            total,
            completed: 0,
            succeeded: 0,
            failed: 0,
            last_completed: None,
            running: Vec::new(),
            subcalls: Vec::with_capacity(total),
            started_at: Some(chrono::Utc::now().to_rfc3339()),
            is_finished: total == 0,
        }
    }

    /// 进度百分比
    pub fn percent(&self) -> f64 {
        if self.total == 0 {
            return 100.0;
        }
        (self.completed as f64 / self.total as f64) * 100.0
    }

    /// 更新子调用状态
    pub fn update_subcall(
        &mut self,
        index: usize,
        state: BatchSubcallState,
        output: Option<String>,
        error: Option<String>,
    ) {
        if let Some(subcall) = self.subcalls.iter_mut().find(|s| s.index == index) {
            subcall.state = state;
            if let Some(o) = output {
                subcall.output = Some(o);
            }
            if let Some(e) = error {
                subcall.error = Some(e);
            }
        }
        self.recalculate();
    }

    /// 添加运行的子调用
    pub fn add_running(&mut self, name: String) {
        self.running.push(name);
    }

    /// 移除完成的子调用
    pub fn remove_running(&mut self, name: &str) {
        self.running.retain(|n| n != name);
    }

    /// 重新计算统计
    fn recalculate(&mut self) {
        self.succeeded = self
            .subcalls
            .iter()
            .filter(|s| s.state == BatchSubcallState::Succeeded)
            .count();
        self.failed = self
            .subcalls
            .iter()
            .filter(|s| s.state == BatchSubcallState::Failed)
            .count();
        // R13-BATCH-1 修复：Cancelled 未计入 completed。原实现下若子调用被取消，
        // is_finished 永远无法达成（completed < total），且被取消的子调用也不再
        // 出现在 next_ready_operations 的候选里，导致整个 batch 陷入"不再推进、
        // 永不完结"的死局（调度死锁/状态泄漏）。取消应视作已消耗的槽位计入完成数。
        let cancelled = self
            .subcalls
            .iter()
            .filter(|s| s.state == BatchSubcallState::Cancelled)
            .count();
        self.completed = self.succeeded + self.failed + cancelled;
        self.is_finished = self.completed >= self.total;
    }

    /// 格式化进度条
    pub fn progress_bar(&self, width: usize) -> String {
        let filled = (self.completed * width)
            .checked_div(self.total)
            .unwrap_or(0);
        let empty = width.saturating_sub(filled);
        format!(
            "[{}{}] {}/{} ({:.0}%)",
            "█".repeat(filled),
            "░".repeat(empty),
            self.completed,
            self.total,
            self.percent()
        )
    }

    /// 格式化批量进度摘要
    pub fn format_summary(&self) -> String {
        let mut summary = format!(
            "批量处理进度: {} 成功, {} 失败, {} 运行中 (共 {} 个)\n",
            self.succeeded,
            self.failed,
            self.running.len(),
            self.total
        );
        summary.push_str(&self.progress_bar(30));
        summary.push('\n');

        if !self.running.is_empty() {
            summary.push_str(&format!("运行中: {}\n", self.running.join(", ")));
        }

        if let Some(ref last) = self.last_completed {
            summary.push_str(&format!("最近完成: {}\n", last));
        }

        summary
    }
}

// =============================================================================
// 批量操作配置
// =============================================================================

/// 批量操作配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchConfig {
    /// 最大并发数
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    /// 失败时是否继续
    #[serde(default = "default_continue_on_error")]
    pub continue_on_error: bool,
    /// 单个操作超时（秒）
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// 是否报告进度
    #[serde(default = "default_true")]
    pub report_progress: bool,
}

fn default_max_concurrency() -> usize {
    5
}
fn default_continue_on_error() -> bool {
    true
}
fn default_timeout_secs() -> u64 {
    300
}
fn default_true() -> bool {
    true
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            max_concurrency: default_max_concurrency(),
            continue_on_error: default_continue_on_error(),
            timeout_secs: default_timeout_secs(),
            report_progress: true,
        }
    }
}

// =============================================================================
// 批量操作描述
// =============================================================================

/// 单个批量操作描述
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchOperation {
    /// 操作索引
    pub index: usize,
    /// 工具名称
    pub tool_name: String,
    /// 工具参数（JSON）
    pub arguments: serde_json::Value,
    /// 操作描述
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 依赖的其他操作索引
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<usize>,
}

// =============================================================================
// 批量操作结果
// =============================================================================

/// 批量操作结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResult {
    /// 总操作数
    pub total: usize,
    /// 成功数
    pub succeeded: usize,
    /// 失败数
    pub failed: usize,
    /// 每个操作的结果
    pub results: Vec<BatchOperationResult>,
    /// 总耗时（毫秒）
    pub total_duration_ms: u64,
}

/// 单个操作结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchOperationResult {
    /// 操作索引
    pub index: usize,
    /// 工具名称
    pub tool_name: String,
    /// 是否成功
    pub success: bool,
    /// 输出
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// 错误
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 耗时（毫秒）
    pub duration_ms: u64,
}

// =============================================================================
// 批量执行器
// =============================================================================

/// 批量执行器
///
/// 管理批量操作的执行，支持并发控制、进度追踪和错误处理。
pub struct BatchExecutor {
    progress: BatchProgress,
    operations: Vec<BatchOperation>,
}

impl BatchExecutor {
    /// 创建批量执行器
    pub fn new(
        session_id: impl Into<String>,
        tool_call_id: impl Into<String>,
        _config: BatchConfig,
        operations: Vec<BatchOperation>,
    ) -> Self {
        let total = operations.len();
        let mut progress = BatchProgress::new(session_id, tool_call_id, total);

        // 初始化所有子调用状态
        for op in &operations {
            progress.subcalls.push(BatchSubcallProgress {
                index: op.index,
                tool_name: op.tool_name.clone(),
                tool_call_id: format!("batch_sub_{}", op.index),
                state: BatchSubcallState::Running,
                output: None,
                error: None,
                duration_ms: None,
            });
        }

        Self {
            progress,
            operations,
        }
    }

    /// 获取进度快照
    pub fn progress(&self) -> &BatchProgress {
        &self.progress
    }

    /// 获取进度快照（可修改）
    pub fn progress_mut(&mut self) -> &mut BatchProgress {
        &mut self.progress
    }

    /// 获取操作列表
    pub fn operations(&self) -> &[BatchOperation] {
        &self.operations
    }

    /// 获取下一个可执行的操作（考虑依赖关系）
    pub fn next_ready_operations(&self) -> Vec<&BatchOperation> {
        let completed_indices: Vec<usize> = self
            .progress
            .subcalls
            .iter()
            .filter(|s| s.state == BatchSubcallState::Succeeded)
            .map(|s| s.index)
            .collect();

        self.operations
            .iter()
            .filter(|op| {
                // 尚未完成或失败
                let subcall = self.progress.subcalls.iter().find(|s| s.index == op.index);
                matches!(
                    subcall.map(|s| s.state),
                    Some(BatchSubcallState::Running) | None
                )
            })
            .filter(|op| {
                // 所有依赖已完成
                op.depends_on
                    .iter()
                    .all(|dep| completed_indices.contains(dep))
            })
            .collect()
    }

    /// 是否全部完成
    pub fn is_finished(&self) -> bool {
        self.progress.is_finished
    }

    /// 格式化进度
    pub fn format_progress(&self) -> String {
        self.progress.format_summary()
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_batch_progress_new() {
        let progress = BatchProgress::new("sess_1", "batch_1", 10);
        assert_eq!(progress.total, 10);
        assert_eq!(progress.completed, 0);
        assert_eq!(progress.succeeded, 0);
        assert_eq!(progress.failed, 0);
        assert!(!progress.is_finished);
        assert_eq!(progress.percent(), 0.0);
    }

    #[test]
    fn test_batch_progress_zero_total() {
        let progress = BatchProgress::new("sess_1", "batch_1", 0);
        assert_eq!(progress.percent(), 100.0);
        assert!(progress.is_finished);
    }

    #[test]
    fn test_batch_progress_percent() {
        let progress = BatchProgress {
            session_id: "sess".to_string(),
            tool_call_id: "batch".to_string(),
            total: 10,
            completed: 5,
            succeeded: 4,
            failed: 1,
            last_completed: None,
            running: vec![],
            subcalls: vec![],
            started_at: None,
            is_finished: false,
        };
        assert_eq!(progress.percent(), 50.0);
    }

    #[test]
    fn test_batch_progress_bar() {
        let progress = BatchProgress {
            session_id: "sess".to_string(),
            tool_call_id: "batch".to_string(),
            total: 10,
            completed: 3,
            succeeded: 3,
            failed: 0,
            last_completed: None,
            running: vec![],
            subcalls: vec![],
            started_at: None,
            is_finished: false,
        };
        let bar = progress.progress_bar(10);
        assert!(bar.contains("███"));
        assert!(bar.contains("3/10"));
        assert!(bar.contains("30%"));
    }

    #[test]
    fn test_batch_subcall_state_display() {
        assert_eq!(BatchSubcallState::Running.to_string(), "执行中");
        assert_eq!(BatchSubcallState::Succeeded.to_string(), "成功");
        assert_eq!(BatchSubcallState::Failed.to_string(), "失败");
        assert_eq!(BatchSubcallState::Cancelled.to_string(), "已取消");
    }

    #[test]
    fn test_batch_subcall_state_serialization() {
        let states = vec![
            (BatchSubcallState::Running, "running"),
            (BatchSubcallState::Succeeded, "succeeded"),
            (BatchSubcallState::Failed, "failed"),
            (BatchSubcallState::Cancelled, "cancelled"),
        ];
        for (state, expected) in states {
            let json = serde_json::to_string(&state).unwrap();
            assert!(json.contains(expected), "期望 {} 包含 {}", json, expected);
        }
    }

    #[test]
    fn test_batch_progress_format_summary() {
        let progress = BatchProgress {
            session_id: "sess".to_string(),
            tool_call_id: "batch".to_string(),
            total: 5,
            completed: 3,
            succeeded: 2,
            failed: 1,
            last_completed: Some("sub_3".to_string()),
            running: vec!["sub_4".to_string(), "sub_5".to_string()],
            subcalls: vec![],
            started_at: None,
            is_finished: false,
        };
        let summary = progress.format_summary();
        assert!(summary.contains("2 成功"));
        assert!(summary.contains("1 失败"));
        assert!(summary.contains("运行中"));
        assert!(summary.contains("sub_3"));
    }

    #[test]
    fn test_batch_config_default() {
        let config = BatchConfig::default();
        assert_eq!(config.max_concurrency, 5);
        assert!(config.continue_on_error);
        assert_eq!(config.timeout_secs, 300);
        assert!(config.report_progress);
    }

    #[test]
    fn test_batch_config_serialization() {
        let config = BatchConfig {
            max_concurrency: 10,
            continue_on_error: false,
            timeout_secs: 600,
            report_progress: true,
        };
        let json = serde_json::to_string(&config).unwrap();
        let decoded: BatchConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.max_concurrency, 10);
        assert!(!decoded.continue_on_error);
        assert_eq!(decoded.timeout_secs, 600);
    }

    #[test]
    fn test_batch_executor_operations() {
        let operations = vec![
            BatchOperation {
                index: 0,
                tool_name: "read_file".to_string(),
                arguments: serde_json::json!({"path": "/tmp/a.txt"}),
                description: Some("读取文件 A".to_string()),
                depends_on: vec![],
            },
            BatchOperation {
                index: 1,
                tool_name: "read_file".to_string(),
                arguments: serde_json::json!({"path": "/tmp/b.txt"}),
                description: Some("读取文件 B".to_string()),
                depends_on: vec![0],
            },
        ];
        let executor = BatchExecutor::new("sess_1", "batch_1", BatchConfig::default(), operations);
        assert_eq!(executor.operations().len(), 2);
        assert_eq!(executor.progress().total, 2);
        assert!(!executor.is_finished());
    }

    #[test]
    fn test_batch_executor_dependency_resolution() {
        let operations = vec![
            BatchOperation {
                index: 0,
                tool_name: "read_file".to_string(),
                arguments: serde_json::json!({"path": "/tmp/a.txt"}),
                description: None,
                depends_on: vec![],
            },
            BatchOperation {
                index: 1,
                tool_name: "read_file".to_string(),
                arguments: serde_json::json!({"path": "/tmp/b.txt"}),
                description: None,
                depends_on: vec![0],
            },
            BatchOperation {
                index: 2,
                tool_name: "write_file".to_string(),
                arguments: serde_json::json!({"path": "/tmp/c.txt"}),
                description: None,
                depends_on: vec![],
            },
        ];
        let executor = BatchExecutor::new("sess_1", "batch_1", BatchConfig::default(), operations);
        let ready = executor.next_ready_operations();
        // 操作 0 和 2 没有依赖，应该可以执行；操作 1 依赖 0
        assert_eq!(ready.len(), 2);
        let indices: Vec<usize> = ready.iter().map(|op| op.index).collect();
        assert!(indices.contains(&0));
        assert!(indices.contains(&2));
    }

    #[test]
    fn test_batch_operation_serialization() {
        let op = BatchOperation {
            index: 0,
            tool_name: "read_file".to_string(),
            arguments: serde_json::json!({"path": "/tmp/test.txt"}),
            description: Some("读取测试文件".to_string()),
            depends_on: vec![],
        };
        let json = serde_json::to_string(&op).unwrap();
        let decoded: BatchOperation = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.index, 0);
        assert_eq!(decoded.tool_name, "read_file");
        assert_eq!(decoded.description, Some("读取测试文件".to_string()));
    }

    #[test]
    fn test_batch_result_serialization() {
        let result = BatchResult {
            total: 3,
            succeeded: 2,
            failed: 1,
            results: vec![
                BatchOperationResult {
                    index: 0,
                    tool_name: "read_file".to_string(),
                    success: true,
                    output: Some("file content".to_string()),
                    error: None,
                    duration_ms: 100,
                },
                BatchOperationResult {
                    index: 1,
                    tool_name: "write_file".to_string(),
                    success: false,
                    output: None,
                    error: Some("permission denied".to_string()),
                    duration_ms: 50,
                },
            ],
            total_duration_ms: 150,
        };
        let json = serde_json::to_string(&result).unwrap();
        let decoded: BatchResult = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.total, 3);
        assert_eq!(decoded.succeeded, 2);
        assert_eq!(decoded.failed, 1);
        assert_eq!(decoded.results.len(), 2);
    }
}
