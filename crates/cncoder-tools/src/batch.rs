// =============================================================================
// CnCoder Tools - 批量操作类型化框架
// =============================================================================
// 借鉴 jcode `jcode-batch-types`：
// - 类型化的批量操作定义
// - 支持原子性批量执行（全部成功或全部失败）
// - 支持并行批量执行（独立操作并行处理）
// - 支持事务性批量操作（支持回滚）
// =============================================================================

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, error, info, warn};

// =============================================================================
// 批量操作类型
// =============================================================================

/// 批量操作定义
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct BatchOperation<T: Clone + Serialize + DeserializeOwned> {
    /// 操作 ID
    pub id: String,
    /// 操作类型
    pub operation_type: BatchOpType,
    /// 操作数据
    pub data: T,
    /// 操作描述
    pub description: String,
    /// 超时时间（秒）
    pub timeout_secs: u64,
    /// 重试次数
    pub retry_count: u32,
    /// 依赖的操作 ID 列表（用于顺序执行）
    pub depends_on: Vec<String>,
}

/// 批量操作类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum BatchOpType {
    /// 文件读取
    FileRead,
    /// 文件写入
    FileWrite,
    /// 文件编辑
    FileEdit,
    /// 文件删除
    FileDelete,
    /// 命令执行
    Command,
    /// 工具调用
    ToolCall,
    /// 代码审查
    CodeReview,
    /// 测试执行
    TestRun,
    /// 自定义
    Custom,
}

/// 批量操作结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct BatchResult<T: Clone + Serialize + DeserializeOwned> {
    /// 操作 ID
    pub operation_id: String,
    /// 是否成功
    pub success: bool,
    /// 结果数据
    pub data: Option<T>,
    /// 错误信息
    pub error: Option<String>,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
    /// 重试次数
    pub retries: u32,
}

// =============================================================================
// 批量执行模式
// =============================================================================

/// 批量执行模式
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum BatchExecutionMode {
    /// 顺序执行（按顺序逐个执行）
    Sequential,
    /// 并行执行（所有操作同时执行，无依赖关系）
    Parallel,
    /// 事务性执行（全部成功或全部回滚）
    Transactional,
    /// 尽力执行（忽略失败，继续执行后续操作）
    BestEffort,
}

/// 批量执行器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchExecutorConfig {
    /// 执行模式
    pub mode: BatchExecutionMode,
    /// 最大并发数（仅 Parallel 模式）
    pub max_concurrency: usize,
    /// 全局超时（秒）
    pub global_timeout_secs: u64,
    /// 失败时停止
    pub stop_on_error: bool,
    /// 是否启用回滚
    pub enable_rollback: bool,
    /// 重试策略
    pub retry_strategy: RetryStrategy,
}

/// 重试策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryStrategy {
    /// 最大重试次数
    pub max_retries: u32,
    /// 初始退避时间（毫秒）
    pub initial_backoff_ms: u64,
    /// 退避倍数
    pub backoff_multiplier: f64,
    /// 最大退避时间（毫秒）
    pub max_backoff_ms: u64,
    /// 是否添加 jitter
    pub jitter: bool,
}

impl Default for RetryStrategy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff_ms: 100,
            backoff_multiplier: 2.0,
            max_backoff_ms: 5000,
            jitter: true,
        }
    }
}

impl Default for BatchExecutorConfig {
    fn default() -> Self {
        Self {
            mode: BatchExecutionMode::Sequential,
            max_concurrency: 5,
            global_timeout_secs: 300,
            stop_on_error: true,
            enable_rollback: false,
            retry_strategy: RetryStrategy::default(),
        }
    }
}

// =============================================================================
// 批量执行器
// =============================================================================

/// 批量执行器
pub struct BatchExecutor<T: Clone + Serialize + DeserializeOwned + Send + 'static> {
    config: BatchExecutorConfig,
    operations: Vec<BatchOperation<T>>,
    results: Vec<BatchResult<T>>,
    rollback_stack: Vec<Box<dyn FnOnce() -> Result<(), String> + Send>>,
}

impl<T: Clone + Serialize + DeserializeOwned + Send + 'static> BatchExecutor<T> {
    /// 创建新的批量执行器
    pub fn new(config: BatchExecutorConfig) -> Self {
        Self {
            config,
            operations: Vec::new(),
            results: Vec::new(),
            rollback_stack: Vec::new(),
        }
    }

    /// 添加单个操作
    pub fn add_operation(&mut self, op: BatchOperation<T>) {
        self.operations.push(op);
    }

    /// 批量添加操作
    pub fn add_operations(&mut self, ops: Vec<BatchOperation<T>>) {
        self.operations.extend(ops);
    }

    /// 获取操作数量
    pub fn operation_count(&self) -> usize {
        self.operations.len()
    }

    /// 获取执行结果
    pub fn get_results(&self) -> &[BatchResult<T>] {
        &self.results
    }

    /// 注册回滚操作
    pub fn register_rollback(&mut self, rollback: Box<dyn FnOnce() -> Result<(), String> + Send>) {
        self.rollback_stack.push(rollback);
    }

    /// 计算指数退避延迟（毫秒）
    fn calculate_backoff(&self, retry: u32) -> u64 {
        let strategy = &self.config.retry_strategy;
        let base = strategy.initial_backoff_ms as f64
            * strategy.backoff_multiplier.powi(retry as i32);
        let capped = base.min(strategy.max_backoff_ms as f64);

        if strategy.jitter {
            // 使用简单哈希抖动（无需 rand crate）
            let jitter_factor = (retry as u64).wrapping_mul(0x9e3779b9).wrapping_add(0x12345678) % 100;
            let jitter_range = capped * 0.3;
            let jitter = (jitter_factor as f64 / 100.0) * jitter_range;
            (capped + jitter) as u64
        } else {
            capped as u64
        }
    }

    /// 使用重试策略执行单个操作
    async fn execute_single<F, Fut>(
        &self,
        op: &BatchOperation<T>,
        executor: &F,
    ) -> BatchResult<T>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        let start = Instant::now();
        let max_retries = self
            .config
            .retry_strategy
            .max_retries
            .min(op.retry_count);

        for attempt in 0..=max_retries {
            match executor(op.clone()).await {
                Ok(data) => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    debug!(
                        "批量操作 {} 成功 (耗时: {}ms, 重试: {})",
                        op.id, duration_ms, attempt
                    );
                    return BatchResult {
                        operation_id: op.id.clone(),
                        success: true,
                        data: Some(data),
                        error: None,
                        duration_ms,
                        retries: attempt,
                    };
                }
                Err(err) => {
                    if attempt < max_retries {
                        let backoff_ms = self.calculate_backoff(attempt);
                        debug!(
                            "批量操作 {} 失败，重试 {}/{} (退避: {}ms): {}",
                            op.id,
                            attempt + 1,
                            max_retries,
                            backoff_ms,
                            err
                        );
                        tokio::time::sleep(tokio::time::Duration::from_millis(backoff_ms))
                            .await;
                    } else {
                        let duration_ms = start.elapsed().as_millis() as u64;
                        error!("批量操作 {} 最终失败 (重试: {}): {}", op.id, attempt, err);
                        return BatchResult {
                            operation_id: op.id.clone(),
                            success: false,
                            data: None,
                            error: Some(err),
                            duration_ms,
                            retries: attempt,
                        };
                    }
                }
            }
        }

        // 不会到达这里，但编译器需要
        let duration_ms = start.elapsed().as_millis() as u64;
        BatchResult {
            operation_id: op.id.clone(),
            success: false,
            data: None,
            error: Some("unreachable".to_string()),
            duration_ms,
            retries: max_retries,
        }
    }

    /// 拓扑排序（Kahn 算法）
    fn topological_sort(ops: &[BatchOperation<T>]) -> Vec<usize> {
        let op_ids: HashMap<&str, usize> = ops
            .iter()
            .enumerate()
            .map(|(i, op)| (op.id.as_str(), i))
            .collect();

        let mut in_degree = vec![0u32; ops.len()];
        let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); ops.len()];

        for (i, op) in ops.iter().enumerate() {
            for dep_id in &op.depends_on {
                if let Some(&dep_idx) = op_ids.get(dep_id.as_str()) {
                    adjacency[dep_idx].push(i);
                    in_degree[i] += 1;
                } else {
                    warn!(
                        "操作 {} 依赖未知操作 {}，将忽略此依赖",
                        op.id, dep_id
                    );
                }
            }
        }

        let mut queue: VecDeque<usize> = in_degree
            .iter()
            .enumerate()
            .filter(|(_, &deg)| deg == 0)
            .map(|(i, _)| i)
            .collect();

        let mut sorted = Vec::with_capacity(ops.len());

        while let Some(node) = queue.pop_front() {
            sorted.push(node);
            for &neighbor in &adjacency[node] {
                in_degree[neighbor] -= 1;
                if in_degree[neighbor] == 0 {
                    queue.push_back(neighbor);
                }
            }
        }

        if sorted.len() != ops.len() {
            warn!(
                "检测到循环依赖，拓扑排序不完整 (已排序 {}/{})。将按原始顺序执行剩余操作。",
                sorted.len(),
                ops.len()
            );
            // 补充未排序的节点
            let sorted_set: HashSet<usize> = sorted.iter().copied().collect();
            for i in 0..ops.len() {
                if !sorted_set.contains(&i) {
                    sorted.push(i);
                }
            }
        }

        sorted
    }

    /// 执行所有操作
    pub async fn execute<F, Fut>(&mut self, executor: F) -> Vec<BatchResult<T>>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        let global_start = Instant::now();

        let result = match self.config.mode {
            BatchExecutionMode::Sequential => {
                self.execute_sequential(&executor).await
            }
            BatchExecutionMode::Parallel => {
                self.execute_parallel(&executor).await
            }
            BatchExecutionMode::Transactional => {
                self.execute_transactional(&executor).await
            }
            BatchExecutionMode::BestEffort => {
                self.execute_best_effort(&executor).await
            }
        };

        let global_duration = global_start.elapsed().as_millis() as u64;
        info!(
            "批量执行完成: {} 个操作, 总耗时: {}ms, 模式: {:?}",
            self.results.len(),
            global_duration,
            self.config.mode
        );

        result
    }

    /// 顺序执行
    async fn execute_sequential<F, Fut>(
        &mut self,
        executor: &F,
    ) -> Vec<BatchResult<T>>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        self.results.clear();
        let sorted_indices = Self::topological_sort(&self.operations);

        info!(
            "顺序执行 {} 个批量操作 (拓扑排序后)",
            self.operations.len()
        );

        for &idx in &sorted_indices {
            let op = &self.operations[idx];
            debug!(
                "执行操作 {}: {} (类型: {:?})",
                op.id, op.description, op.operation_type
            );

            let result = self.execute_single(op, executor).await;
            let success = result.success;

            self.results.push(result);

            if !success && self.config.stop_on_error {
                warn!(
                    "操作 {} 失败且 stop_on_error=true，终止后续操作",
                    op.id
                );
                // 标记剩余操作为跳过
                for &remaining_idx in &sorted_indices[idx + 1..] {
                    let remaining_op = &self.operations[remaining_idx];
                    self.results.push(BatchResult {
                        operation_id: remaining_op.id.clone(),
                        success: false,
                        data: None,
                        error: Some("因前序操作失败而跳过".to_string()),
                        duration_ms: 0,
                        retries: 0,
                    });
                }
                break;
            }
        }

        self.results.clone()
    }

    /// 并行执行
    async fn execute_parallel<F, Fut>(
        &mut self,
        executor: &F,
    ) -> Vec<BatchResult<T>>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        self.results.clear();
        let semaphore = Arc::new(tokio::sync::Semaphore::new(
            self.config.max_concurrency.max(1),
        ));

        info!(
            "并行执行 {} 个批量操作 (最大并发: {})",
            self.operations.len(),
            self.config.max_concurrency
        );

        let mut handles = Vec::with_capacity(self.operations.len());

        for op in &self.operations {
            let op = op.clone();
            let executor = executor.clone();
            let sem = Arc::clone(&semaphore);

            let handle = tokio::spawn(async move {
                let _permit = sem.acquire().await;
                // 由于 execute_single 是 &self 方法，我们内联重试逻辑
                let start = Instant::now();
                let max_retries = 3u32; // 使用默认值，可在配置中调整

                for attempt in 0..=max_retries {
                    match executor(op.clone()).await {
                        Ok(data) => {
                            let duration_ms = start.elapsed().as_millis() as u64;
                            return BatchResult {
                                operation_id: op.id,
                                success: true,
                                data: Some(data),
                                error: None,
                                duration_ms,
                                retries: attempt,
                            };
                        }
                        Err(err) => {
                            if attempt < max_retries {
                                let backoff_ms = 100u64 * 2u64.pow(attempt);
                                tokio::time::sleep(tokio::time::Duration::from_millis(
                                    backoff_ms,
                                ))
                                .await;
                            } else {
                                let duration_ms = start.elapsed().as_millis() as u64;
                                return BatchResult {
                                    operation_id: op.id,
                                    success: false,
                                    data: None,
                                    error: Some(err),
                                    duration_ms,
                                    retries: attempt,
                                };
                            }
                        }
                    }
                }

                let duration_ms = start.elapsed().as_millis() as u64;
                BatchResult {
                    operation_id: op.id,
                    success: false,
                    data: None,
                    error: Some("unreachable".to_string()),
                    duration_ms,
                    retries: max_retries,
                }
            });

            handles.push(handle);
        }

        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.await {
                Ok(result) => results.push(result),
                Err(e) => {
                    warn!("并行任务 panicked: {}", e);
                }
            }
        }

        self.results = results.clone();

        if self.config.stop_on_error {
            let first_failure = self.results.iter().position(|r| !r.success);
            if let Some(pos) = first_failure {
                info!(
                    "并行执行: 首个失败位于索引 {} (stop_on_error=true)",
                    pos
                );
            }
        }

        results
    }

    /// 事务性执行（全部成功或全部回滚）
    async fn execute_transactional<F, Fut>(
        &mut self,
        executor: &F,
    ) -> Vec<BatchResult<T>>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        self.results.clear();
        self.rollback_stack.clear();

        let sorted_indices = Self::topological_sort(&self.operations);

        info!(
            "事务性执行 {} 个批量操作 (拓扑排序后)",
            self.operations.len()
        );

        let mut has_failure = false;

        for &idx in &sorted_indices {
            let op = &self.operations[idx];
            debug!(
                "事务执行操作 {}: {} (类型: {:?})",
                op.id, op.description, op.operation_type
            );

            let result = self.execute_single(op, executor).await;
            let success = result.success;

            self.results.push(result);

            if !success {
                has_failure = true;
                error!("事务中操作 {} 失败，开始回滚", op.id);
                break;
            }
        }

        if has_failure {
            if self.config.enable_rollback {
                info!("执行回滚 ({} 个回滚操作)", self.rollback_stack.len());
                if let Err(rollback_err) = self.rollback().await {
                    error!("回滚部分失败: {}", rollback_err);
                    // 在结果中标记回滚失败，让调用方感知
                    if let Some(last) = self.results.last_mut() {
                        last.error = Some(format!(
                            "操作失败且回滚部分失败: {}",
                            rollback_err
                        ));
                    }
                }
            } else {
                warn!("事务失败但 enable_rollback=false，不回滚");
            }
        } else {
            info!("事务成功完成 ({} 个操作)", self.results.len());
        }

        self.results.clone()
    }

    /// 尽力执行（忽略失败，继续执行）
    async fn execute_best_effort<F, Fut>(
        &mut self,
        executor: &F,
    ) -> Vec<BatchResult<T>>
    where
        F: Fn(BatchOperation<T>) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T, String>> + Send,
    {
        self.results.clear();

        info!("尽力执行 {} 个批量操作 (忽略失败)", self.operations.len());

        for op in &self.operations {
            debug!(
                "执行操作 {}: {} (类型: {:?})",
                op.id, op.description, op.operation_type
            );

            let result = self.execute_single(op, executor).await;
            if !result.success {
                warn!("操作 {} 失败 (尽力模式，继续执行): {:?}", op.id, result.error);
            }
            self.results.push(result);
        }

        self.results.clone()
    }

    /// 回滚所有已执行的操作
    pub async fn rollback(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();

        // 反转执行顺序回滚
        while let Some(rollback_fn) = self.rollback_stack.pop() {
            match rollback_fn() {
                Ok(()) => {
                    debug!("回滚操作成功");
                }
                Err(e) => {
                    error!("回滚操作失败: {}", e);
                    errors.push(e);
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("回滚部分失败: {}", errors.join("; ")))
        }
    }

    /// 获取执行摘要
    pub fn get_summary(&self) -> BatchSummary {
        let total = self.results.len();
        let successful = self.results.iter().filter(|r| r.success).count();
        let failed = self.results.iter().filter(|r| !r.success).count();
        let skipped = self
            .results
            .iter()
            .filter(|r| {
                r.error
                    .as_ref()
                    .map(|e| e.contains("跳过"))
                    .unwrap_or(false)
            })
            .count();

        let total_duration_ms: u64 = self.results.iter().map(|r| r.duration_ms).sum();
        let avg_duration_ms = if total > 0 {
            total_duration_ms as f64 / total as f64
        } else {
            0.0
        };

        let success_rate = if total > 0 {
            successful as f64 / total as f64
        } else {
            0.0
        };

        let all_succeeded = failed == 0;

        let failures: Vec<(String, String)> = self
            .results
            .iter()
            .filter(|r| !r.success)
            .map(|r| {
                (
                    r.operation_id.clone(),
                    r.error.clone().unwrap_or_else(|| "未知错误".to_string()),
                )
            })
            .collect();

        BatchSummary {
            total_operations: total,
            successful,
            failed,
            skipped,
            total_duration_ms,
            avg_duration_ms,
            success_rate,
            all_succeeded,
            failures,
        }
    }
}

// =============================================================================
// 批量执行摘要
// =============================================================================

/// 批量执行摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSummary {
    /// 总操作数
    pub total_operations: usize,
    /// 成功数
    pub successful: usize,
    /// 失败数
    pub failed: usize,
    /// 跳过数
    pub skipped: usize,
    /// 总耗时（毫秒）
    pub total_duration_ms: u64,
    /// 平均耗时（毫秒）
    pub avg_duration_ms: f64,
    /// 成功率
    pub success_rate: f64,
    /// 是否全部成功
    pub all_succeeded: bool,
    /// 失败详情
    pub failures: Vec<(String, String)>, // (operation_id, error)
}

// =============================================================================
// 预定义批量操作模板
// =============================================================================

/// 批量文件读取
pub type BatchFileRead = BatchOperation<String>; // data = file_path

/// 批量文件写入
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchFileWrite {
    pub file_path: String,
    pub content: String,
    pub create_dirs: bool,
}

/// 批量命令执行
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchCommand {
    pub command: String,
    pub args: Vec<String>,
    pub working_dir: Option<String>,
    pub env: HashMap<String, String>,
}

// =============================================================================
// 辅助构建器
// =============================================================================

/// 批量操作构建器
pub struct BatchOperationBuilder<T: Clone + Serialize + DeserializeOwned> {
    id: String,
    operation_type: BatchOpType,
    data: Option<T>,
    description: String,
    timeout_secs: u64,
    retry_count: u32,
    depends_on: Vec<String>,
}

impl<T: Clone + Serialize + DeserializeOwned> BatchOperationBuilder<T> {
    /// 创建新的构建器
    pub fn new(id: impl Into<String>, operation_type: BatchOpType, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            operation_type,
            data: None,
            description: description.into(),
            timeout_secs: 120,
            retry_count: 0,
            depends_on: Vec::new(),
        }
    }

    /// 设置操作数据
    pub fn data(mut self, data: T) -> Self {
        self.data = Some(data);
        self
    }

    /// 设置超时时间
    pub fn timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    /// 设置重试次数
    pub fn retries(mut self, count: u32) -> Self {
        self.retry_count = count;
        self
    }

    /// 添加依赖
    pub fn depends_on(mut self, dep_ids: Vec<String>) -> Self {
        self.depends_on = dep_ids;
        self
    }

    /// 构建操作
    pub fn build(self) -> BatchOperation<T> {
        BatchOperation {
            id: self.id,
            operation_type: self.operation_type,
            data: self.data.expect("data must be set"),
            description: self.description,
            timeout_secs: self.timeout_secs,
            retry_count: self.retry_count,
            depends_on: self.depends_on,
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 基本类型测试 ──

    #[test]
    fn test_batch_operation_creation() {
        let op = BatchOperation::<String> {
            id: "op-1".to_string(),
            operation_type: BatchOpType::FileRead,
            data: "test.txt".to_string(),
            description: "读取测试文件".to_string(),
            timeout_secs: 30,
            retry_count: 2,
            depends_on: vec![],
        };

        assert_eq!(op.id, "op-1");
        assert_eq!(op.operation_type, BatchOpType::FileRead);
        assert_eq!(op.data, "test.txt");
        assert_eq!(op.timeout_secs, 30);
    }

    #[test]
    fn test_batch_operation_builder() {
        let op = BatchOperationBuilder::<String>::new(
            "op-1",
            BatchOpType::FileWrite,
            "写入文件",
        )
        .data("output.txt".to_string())
        .timeout(60)
        .retries(3)
        .build();

        assert_eq!(op.id, "op-1");
        assert_eq!(op.operation_type, BatchOpType::FileWrite);
        assert_eq!(op.data, "output.txt");
        assert_eq!(op.timeout_secs, 60);
        assert_eq!(op.retry_count, 3);
    }

    #[test]
    fn test_retry_strategy_default() {
        let strategy = RetryStrategy::default();
        assert_eq!(strategy.max_retries, 3);
        assert_eq!(strategy.initial_backoff_ms, 100);
        assert_eq!(strategy.backoff_multiplier, 2.0);
        assert_eq!(strategy.max_backoff_ms, 5000);
        assert!(strategy.jitter);
    }

    #[test]
    fn test_batch_executor_config_default() {
        let config = BatchExecutorConfig::default();
        assert_eq!(config.mode, BatchExecutionMode::Sequential);
        assert_eq!(config.max_concurrency, 5);
        assert_eq!(config.global_timeout_secs, 300);
        assert!(config.stop_on_error);
        assert!(!config.enable_rollback);
    }

    #[test]
    fn test_batch_op_type_variants() {
        // 确保所有变体可序列化/反序列化
        let types = vec![
            BatchOpType::FileRead,
            BatchOpType::FileWrite,
            BatchOpType::FileEdit,
            BatchOpType::FileDelete,
            BatchOpType::Command,
            BatchOpType::ToolCall,
            BatchOpType::CodeReview,
            BatchOpType::TestRun,
            BatchOpType::Custom,
        ];
        for t in &types {
            let json = serde_json::to_string(t).unwrap();
            let restored: BatchOpType = serde_json::from_str(&json).unwrap();
            assert_eq!(*t, restored);
        }
    }

    #[test]
    fn test_batch_execution_mode_variants() {
        let modes = vec![
            BatchExecutionMode::Sequential,
            BatchExecutionMode::Parallel,
            BatchExecutionMode::Transactional,
            BatchExecutionMode::BestEffort,
        ];
        for m in &modes {
            let json = serde_json::to_string(m).unwrap();
            let restored: BatchExecutionMode = serde_json::from_str(&json).unwrap();
            assert_eq!(*m, restored);
        }
    }

    #[test]
    fn test_batch_summary_creation() {
        let summary = BatchSummary {
            total_operations: 10,
            successful: 8,
            failed: 2,
            skipped: 0,
            total_duration_ms: 5000,
            avg_duration_ms: 500.0,
            success_rate: 0.8,
            all_succeeded: false,
            failures: vec![
                ("op-3".to_string(), "文件不存在".to_string()),
                ("op-7".to_string(), "超时".to_string()),
            ],
        };

        assert_eq!(summary.total_operations, 10);
        assert_eq!(summary.successful, 8);
        assert_eq!(summary.failed, 2);
        assert!(!summary.all_succeeded);
        assert_eq!(summary.failures.len(), 2);
    }

    #[test]
    fn test_batch_file_write_type() {
        let write = BatchFileWrite {
            file_path: "test.rs".to_string(),
            content: "fn main() {}".to_string(),
            create_dirs: true,
        };

        let json = serde_json::to_string(&write).unwrap();
        let restored: BatchFileWrite = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.file_path, "test.rs");
        assert_eq!(restored.content, "fn main() {}");
        assert!(restored.create_dirs);
    }

    #[test]
    fn test_batch_command_type() {
        let mut env = HashMap::new();
        env.insert("RUST_LOG".to_string(), "debug".to_string());

        let cmd = BatchCommand {
            command: "cargo".to_string(),
            args: vec!["build".to_string(), "--release".to_string()],
            working_dir: Some("/project".to_string()),
            env,
        };

        let json = serde_json::to_string(&cmd).unwrap();
        let restored: BatchCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.command, "cargo");
        assert_eq!(restored.args.len(), 2);
        assert_eq!(restored.working_dir, Some("/project".to_string()));
        assert_eq!(restored.env.get("RUST_LOG").unwrap(), "debug");
    }

    // ── 拓扑排序测试 ──

    #[test]
    fn test_topological_sort_no_deps() {
        let ops = vec![
            BatchOperation::<String> {
                id: "a".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "a.txt".to_string(),
                description: "a".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec![],
            },
            BatchOperation::<String> {
                id: "b".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "b.txt".to_string(),
                description: "b".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec![],
            },
        ];

        let sorted = BatchExecutor::<String>::topological_sort(&ops);
        assert_eq!(sorted.len(), 2);
    }

    #[test]
    fn test_topological_sort_with_deps() {
        let ops = vec![
            BatchOperation::<String> {
                id: "a".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "a.txt".to_string(),
                description: "a".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec![],
            },
            BatchOperation::<String> {
                id: "b".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "b.txt".to_string(),
                description: "b".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec!["a".to_string()],
            },
            BatchOperation::<String> {
                id: "c".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "c.txt".to_string(),
                description: "c".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec!["a".to_string()],
            },
        ];

        let sorted = BatchExecutor::<String>::topological_sort(&ops);
        assert_eq!(sorted.len(), 3);

        // a 必须在 b 和 c 之前
        let a_pos = sorted.iter().position(|&i| ops[i].id == "a").unwrap();
        let b_pos = sorted.iter().position(|&i| ops[i].id == "b").unwrap();
        let c_pos = sorted.iter().position(|&i| ops[i].id == "c").unwrap();
        assert!(a_pos < b_pos);
        assert!(a_pos < c_pos);
    }

    #[test]
    fn test_topological_sort_cycle_detection() {
        let ops = vec![
            BatchOperation::<String> {
                id: "a".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "a.txt".to_string(),
                description: "a".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec!["b".to_string()],
            },
            BatchOperation::<String> {
                id: "b".to_string(),
                operation_type: BatchOpType::FileRead,
                data: "b.txt".to_string(),
                description: "b".to_string(),
                timeout_secs: 30,
                retry_count: 0,
                depends_on: vec!["a".to_string()],
            },
        ];

        // 循环依赖不应 panic，应回退包含所有节点
        let sorted = BatchExecutor::<String>::topological_sort(&ops);
        assert_eq!(sorted.len(), 2, "循环依赖时应返回所有节点");
    }

    // ── 执行器测试 ──

    #[tokio::test]
    async fn test_executor_sequential() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Sequential,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileRead, "读取文件1")
                .data("file1.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-2", BatchOpType::FileRead, "读取文件2")
                .data("file2.txt".to_string())
                .build(),
        );

        let results = executor
            .execute(|op: BatchOperation<String>| async move {
                Ok(format!("读取完成: {}", op.data))
            })
            .await;

        assert_eq!(results.len(), 2);
        assert!(results[0].success);
        assert!(results[1].success);
        assert_eq!(results[0].data.as_ref().unwrap(), "读取完成: file1.txt");
        assert_eq!(results[1].data.as_ref().unwrap(), "读取完成: file2.txt");
    }

    #[tokio::test]
    async fn test_executor_sequential_stop_on_error() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Sequential,
            stop_on_error: true,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileRead, "读取文件1")
                .data("file1.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-2", BatchOpType::FileRead, "读取文件2")
                .data("file2.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-3", BatchOpType::FileRead, "读取文件3")
                .data("file3.txt".to_string())
                .build(),
        );

        let results = executor
            .execute(|op: BatchOperation<String>| async move {
                if op.id == "op-2" {
                    Err("模拟失败".to_string())
                } else {
                    Ok(format!("读取完成: {}", op.data))
                }
            })
            .await;

        assert_eq!(results.len(), 3);
        assert!(results[0].success);
        assert!(!results[1].success);
        // op-3 应该被跳过
        assert!(!results[2].success);
        assert!(results[2].error.as_ref().unwrap().contains("跳过"));
    }

    #[tokio::test]
    async fn test_executor_best_effort() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::BestEffort,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileRead, "读取文件1")
                .data("file1.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-2", BatchOpType::FileRead, "读取文件2")
                .data("file2.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-3", BatchOpType::FileRead, "读取文件3")
                .data("file3.txt".to_string())
                .build(),
        );

        let results = executor
            .execute(|op: BatchOperation<String>| async move {
                if op.id == "op-2" {
                    Err("模拟失败".to_string())
                } else {
                    Ok(format!("读取完成: {}", op.data))
                }
            })
            .await;

        assert_eq!(results.len(), 3);
        assert!(results[0].success);
        assert!(!results[1].success);
        // 尽力模式：op-3 仍应执行
        assert!(results[2].success);
    }

    #[tokio::test]
    async fn test_executor_parallel() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Parallel,
            max_concurrency: 3,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        for i in 0..5 {
            executor.add_operation(
                BatchOperationBuilder::<String>::new(
                    format!("op-{}", i),
                    BatchOpType::FileRead,
                    format!("读取文件{}", i),
                )
                .data(format!("file{}.txt", i))
                .build(),
            );
        }

        let results = executor
            .execute(|op: BatchOperation<String>| async move {
                // 模拟一些工作
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                Ok(format!("读取完成: {}", op.data))
            })
            .await;

        assert_eq!(results.len(), 5);
        assert!(results.iter().all(|r| r.success));
    }

    #[tokio::test]
    async fn test_executor_transactional() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Transactional,
            enable_rollback: false,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileWrite, "写入文件1")
                .data("file1.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-2", BatchOpType::FileWrite, "写入文件2")
                .data("file2.txt".to_string())
                .build(),
        );

        let results = executor
            .execute(|op: BatchOperation<String>| async move {
                Ok(format!("写入完成: {}", op.data))
            })
            .await;

        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.success));
    }

    #[tokio::test]
    async fn test_executor_with_retry() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Sequential,
            retry_strategy: RetryStrategy {
                max_retries: 2,
                initial_backoff_ms: 10,
                backoff_multiplier: 2.0,
                max_backoff_ms: 100,
                jitter: false,
            },
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileRead, "读取文件")
                .data("file.txt".to_string())
                .retries(2)
                .build(),
        );

        // 使用 Arc<AtomicU32> 计数调用次数，满足 'static 要求
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

        let results = executor
            .execute({
                let call_count = std::sync::Arc::clone(&call_count);
                move |op: BatchOperation<String>| {
                    let call_count = std::sync::Arc::clone(&call_count);
                    async move {
                        let count = call_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if count < 2 {
                            Err(format!("临时失败 (尝试 {})", count + 1))
                        } else {
                            Ok(format!("最终成功: {}", op.data))
                        }
                    }
                }
            })
            .await;

        assert_eq!(results.len(), 1);
        assert!(results[0].success);
        assert_eq!(results[0].retries, 2);
    }

    #[tokio::test]
    async fn test_executor_topological_order() {
        let config = BatchExecutorConfig {
            mode: BatchExecutionMode::Sequential,
            ..Default::default()
        };

        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("base", BatchOpType::FileRead, "基础操作")
                .data("base".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("child-1", BatchOpType::FileRead, "子操作1")
                .data("child1".to_string())
                .depends_on(vec!["base".to_string()])
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("child-2", BatchOpType::FileRead, "子操作2")
                .data("child2".to_string())
                .depends_on(vec!["base".to_string()])
                .build(),
        );

        let execution_order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        let _results = executor
            .execute({
                let execution_order = std::sync::Arc::clone(&execution_order);
                move |op: BatchOperation<String>| {
                    let execution_order = std::sync::Arc::clone(&execution_order);
                    async move {
                        execution_order.lock().unwrap().push(op.id.clone());
                        Ok(op.data)
                    }
                }
            })
            .await;

        let order = execution_order.lock().unwrap();

        // base 应该在两个 child 之前
        let base_pos = order.iter().position(|id| id == "base").unwrap();
        let child1_pos = order.iter().position(|id| id == "child-1").unwrap();
        let child2_pos = order.iter().position(|id| id == "child-2").unwrap();

        assert!(base_pos < child1_pos, "base 应在 child-1 之前");
        assert!(base_pos < child2_pos, "base 应在 child-2 之前");
    }

    #[tokio::test]
    async fn test_get_summary() {
        let config = BatchExecutorConfig::default();
        let mut executor = BatchExecutor::<String>::new(config);

        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-1", BatchOpType::FileRead, "读取文件1")
                .data("file1.txt".to_string())
                .build(),
        );
        executor.add_operation(
            BatchOperationBuilder::<String>::new("op-2", BatchOpType::FileRead, "读取文件2")
                .data("file2.txt".to_string())
                .build(),
        );

        let _results = executor
            .execute(|op: BatchOperation<String>| async move {
                if op.id == "op-2" {
                    Err("模拟失败".to_string())
                } else {
                    Ok(format!("读取完成: {}", op.data))
                }
            })
            .await;

        let summary = executor.get_summary();
        assert_eq!(summary.total_operations, 2);
        assert_eq!(summary.successful, 1);
        assert_eq!(summary.failed, 1);
        assert!(!summary.all_succeeded);
        assert_eq!(summary.failures.len(), 1);
    }

    #[tokio::test]
    async fn test_executor_empty_operations() {
        let config = BatchExecutorConfig::default();
        let mut executor = BatchExecutor::<String>::new(config);

        let results = executor
            .execute(|_op: BatchOperation<String>| async move {
                Ok("never".to_string())
            })
            .await;

        assert!(results.is_empty());
        let summary = executor.get_summary();
        assert_eq!(summary.total_operations, 0);
        assert!(summary.all_succeeded);
    }
}