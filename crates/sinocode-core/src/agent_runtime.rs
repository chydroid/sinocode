// =============================================================================
// SinoCode Core - Agent Runtime（独立运行时架构）
// =============================================================================
// 借鉴 jcode `jcode-agent-runtime` 的独立运行时设计：
// 将 Agent 执行生命周期与工具执行分离，形成独立的运行时抽象层。
//
// ⚠️ 模块状态：孤岛模块（island）
//    - AgentRuntime 类型已完整实现，但尚未接入 agent.rs 的 Agent Loop
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 AgentRuntime 包装 AgentLoop，提供策略/指标/生命周期管理
//
// 核心概念：
// - RuntimeStrategy：执行策略（Sequential/Parallel/Swarm/Adaptive）
// - RuntimePhase：运行时阶段（Init/Planning/Executing/Verifying/Completing）
// - RuntimeMetrics：运行时指标（耗时、token 消耗、工具调用次数等）
// - RuntimeConfig：运行时配置（超时、重试、并发等）
// - AgentRuntime：运行时主控，管理整个执行生命周期
//
// 与现有 Agent Loop 的关系：
//   - Agent Loop 负责状态机转换和推理-执行循环
//   - Agent Runtime 负责运行时的配置、策略、指标和生命周期管理
//   - 两者互补：AgentRuntime 包装 AgentLoop，提供更高层次的运行时控制
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;
use tracing::{debug, info};

// =============================================================================
// 运行时策略
// =============================================================================

/// 运行时执行策略（借鉴 jcode `RuntimeStrategy`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum RuntimeStrategy {
    /// 顺序执行：单 Agent 顺序完成任务
    Sequential,
    /// 并行执行：多 Agent 并行完成独立子任务
    Parallel,
    /// Swarm 协作：多 Agent 通过消息通道协调
    Swarm,
    /// 自适应：根据任务复杂度自动选择策略
    #[default]
    Adaptive,
}

impl RuntimeStrategy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::Parallel => "parallel",
            Self::Swarm => "swarm",
            Self::Adaptive => "adaptive",
        }
    }
}

// =============================================================================
// 运行时阶段
// =============================================================================

/// 运行时阶段（借鉴 jcode `RuntimePhase`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePhase {
    /// 初始化：加载配置、建立连接、预热缓存
    Init,
    /// 规划：分析任务、生成执行计划
    Planning,
    /// 执行：运行工具调用、处理结果
    Executing,
    /// 验证：检查执行结果、运行测试
    Verifying,
    /// 完成：汇总结果、清理资源
    Completing,
    /// 错误：处理异常、执行回滚
    Error,
    /// 终止：用户中断或超时终止
    Aborted,
}

impl std::fmt::Display for RuntimePhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Init => write!(f, "初始化"),
            Self::Planning => write!(f, "规划"),
            Self::Executing => write!(f, "执行"),
            Self::Verifying => write!(f, "验证"),
            Self::Completing => write!(f, "完成"),
            Self::Error => write!(f, "错误"),
            Self::Aborted => write!(f, "已终止"),
        }
    }
}

// =============================================================================
// 运行时配置
// =============================================================================

/// 运行时配置（借鉴 jcode `RuntimeConfig`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// 执行策略
    #[serde(default)]
    pub strategy: RuntimeStrategy,

    /// 单次推理超时（秒）
    #[serde(default = "default_inference_timeout_secs")]
    pub inference_timeout_secs: u64,

    /// 总任务超时（秒，0 表示无限制）
    #[serde(default)]
    pub total_timeout_secs: u64,

    /// 最大推理轮次
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,

    /// 最大并行 Agent 数（Parallel/Swarm 策略）
    #[serde(default = "default_max_parallel_agents")]
    pub max_parallel_agents: usize,

    /// 工具调用失败重试次数
    #[serde(default = "default_max_retries")]
    pub max_retries: usize,

    /// 重试退避基数（毫秒）
    #[serde(default = "default_retry_backoff_ms")]
    pub retry_backoff_ms: u64,

    /// 是否启用进度追踪
    #[serde(default = "default_true")]
    pub enable_progress_tracking: bool,

    /// 是否启用自动恢复
    #[serde(default = "default_true")]
    pub enable_auto_recovery: bool,

    /// 是否启用反思循环
    #[serde(default = "default_true")]
    pub enable_reflection: bool,

    /// 自定义元数据
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

fn default_inference_timeout_secs() -> u64 {
    120
}

fn default_max_turns() -> usize {
    50
}

fn default_max_parallel_agents() -> usize {
    4
}

fn default_max_retries() -> usize {
    3
}

fn default_retry_backoff_ms() -> u64 {
    1000
}

fn default_true() -> bool {
    true
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            strategy: RuntimeStrategy::default(),
            inference_timeout_secs: default_inference_timeout_secs(),
            total_timeout_secs: 0,
            max_turns: default_max_turns(),
            max_parallel_agents: default_max_parallel_agents(),
            max_retries: default_max_retries(),
            retry_backoff_ms: default_retry_backoff_ms(),
            enable_progress_tracking: true,
            enable_auto_recovery: true,
            enable_reflection: true,
            metadata: HashMap::new(),
        }
    }
}

// =============================================================================
// 运行时指标
// =============================================================================

/// 运行时指标（借鉴 jcode `RuntimeMetrics`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeMetrics {
    /// 开始时间
    pub started_at: DateTime<Utc>,

    /// 结束时间
    pub finished_at: Option<DateTime<Utc>>,

    /// 总耗时（毫秒）
    pub total_duration_ms: u64,

    /// 各阶段耗时（毫秒）
    pub phase_durations: HashMap<String, u64>,

    /// 总推理轮次
    pub total_turns: usize,

    /// 总工具调用次数
    pub total_tool_calls: usize,

    /// 成功的工具调用次数
    pub successful_tool_calls: usize,

    /// 失败的工具调用次数
    pub failed_tool_calls: usize,

    /// 总 token 消耗（输入）
    pub total_input_tokens: u64,

    /// 总 token 消耗（输出）
    pub total_output_tokens: u64,

    /// 缓存命中的 token 数
    pub cache_hit_tokens: u64,

    /// 上下文压缩次数
    pub compaction_count: usize,

    /// 错误恢复次数
    pub recovery_count: usize,

    /// 当前阶段
    pub current_phase: RuntimePhase,

    /// 进度百分比（0-100）
    pub progress_percent: u8,

    /// 状态消息
    pub status_message: String,
}

impl Default for RuntimeMetrics {
    fn default() -> Self {
        Self {
            started_at: Utc::now(),
            finished_at: None,
            total_duration_ms: 0,
            phase_durations: HashMap::new(),
            total_turns: 0,
            total_tool_calls: 0,
            successful_tool_calls: 0,
            failed_tool_calls: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            cache_hit_tokens: 0,
            compaction_count: 0,
            recovery_count: 0,
            current_phase: RuntimePhase::Init,
            progress_percent: 0,
            status_message: String::new(),
        }
    }
}

impl RuntimeMetrics {
    /// 计算 token 效率（输出 token / 输入 token）
    pub fn token_efficiency(&self) -> f64 {
        if self.total_input_tokens == 0 {
            return 0.0;
        }
        self.total_output_tokens as f64 / self.total_input_tokens as f64
    }

    /// 计算工具调用成功率
    pub fn tool_success_rate(&self) -> f64 {
        if self.total_tool_calls == 0 {
            return 1.0;
        }
        self.successful_tool_calls as f64 / self.total_tool_calls as f64
    }

    /// 计算缓存命中率（缓存命中 token / 总输入 token）
    ///
    /// 注意口径：`cache_hit_tokens` 累加的是 provider 返回的
    /// `cache_read_input_tokens`，`total_input_tokens` 累加的是各协议
    /// 口径下的输入 token（Anthropic 为不含缓存命中的 base 输入，
    /// 实际账单口径见 `Usage::billable_input_tokens`）。该比率用于
    /// 会话级趋势观测，不是精确计费口径。
    pub fn cache_hit_rate(&self) -> f64 {
        if self.total_input_tokens == 0 {
            return 0.0;
        }
        self.cache_hit_tokens as f64 / self.total_input_tokens as f64
    }

    /// 生成摘要
    pub fn summary(&self) -> String {
        let duration_secs = self.total_duration_ms as f64 / 1000.0;
        let cache_part = if self.cache_hit_tokens > 0 {
            format!(
                ", 缓存命中 {} tokens (命中率 {:.0}%)",
                self.cache_hit_tokens,
                self.cache_hit_rate() * 100.0
            )
        } else {
            String::new()
        };
        format!(
            "运行时指标: {} 轮, {} 工具调用 (成功率 {:.1}%), \
             {}ms ({:.1}s), 输入 {} tokens, 输出 {} tokens{cache_part}, \
             压缩 {} 次, 恢复 {} 次",
            self.total_turns,
            self.total_tool_calls,
            self.tool_success_rate() * 100.0,
            self.total_duration_ms,
            duration_secs,
            self.total_input_tokens,
            self.total_output_tokens,
            self.compaction_count,
            self.recovery_count,
        )
    }
}

// =============================================================================
// 运行时事件
// =============================================================================

/// 运行时事件（借鉴 jcode `RuntimeEvent`）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RuntimeEvent {
    /// 阶段转换
    #[serde(rename = "phase_changed")]
    PhaseChanged {
        from: RuntimePhase,
        to: RuntimePhase,
        timestamp: DateTime<Utc>,
    },

    /// 工具调用开始
    #[serde(rename = "tool_call_started")]
    ToolCallStarted {
        tool_name: String,
        tool_call_id: String,
        timestamp: DateTime<Utc>,
    },

    /// 工具调用完成
    #[serde(rename = "tool_call_completed")]
    ToolCallCompleted {
        tool_name: String,
        tool_call_id: String,
        success: bool,
        duration_ms: u64,
        timestamp: DateTime<Utc>,
    },

    /// 推理开始
    #[serde(rename = "inference_started")]
    InferenceStarted {
        turn: usize,
        timestamp: DateTime<Utc>,
    },

    /// 推理完成
    #[serde(rename = "inference_completed")]
    InferenceCompleted {
        turn: usize,
        input_tokens: u64,
        output_tokens: u64,
        duration_ms: u64,
        timestamp: DateTime<Utc>,
    },

    /// 上下文压缩
    #[serde(rename = "compaction")]
    Compaction {
        pre_tokens: u64,
        post_tokens: u64,
        duration_ms: u64,
        timestamp: DateTime<Utc>,
    },

    /// 错误恢复
    #[serde(rename = "recovery")]
    Recovery {
        error: String,
        strategy: String,
        timestamp: DateTime<Utc>,
    },

    /// 进度更新
    #[serde(rename = "progress")]
    Progress {
        percent: u8,
        message: String,
        timestamp: DateTime<Utc>,
    },

    /// 运行时完成
    #[serde(rename = "completed")]
    Completed {
        success: bool,
        summary: String,
        timestamp: DateTime<Utc>,
    },
}

/// 事件回调类型
pub type RuntimeEventCallback = Box<dyn Fn(&RuntimeEvent) + Send + Sync>;

// =============================================================================
// Agent Runtime
// =============================================================================

/// Agent Runtime（借鉴 jcode `AgentRuntime`）
///
/// 独立运行时抽象，管理 Agent 执行的完整生命周期。
/// 与 Agent Loop 互补：Runtime 提供高层控制，Loop 提供底层状态机。
pub struct AgentRuntime {
    /// 运行时配置
    pub config: RuntimeConfig,

    /// 运行时指标
    pub metrics: Arc<Mutex<RuntimeMetrics>>,

    /// 开始时间
    start_time: Instant,

    /// 当前阶段开始时间
    ///
    /// Bug 修复：原为 `Instant`（不可变），`transition_phase(&self)` 无法重置它，
    /// 导致每次阶段转换都用运行启动时刻计算 elapsed，各阶段耗时全部错误且在重入
    /// 时间一阶段时累加。改为 `Mutex<Instant>` 以便在转换时重置为当前时刻。
    phase_start: std::sync::Mutex<Instant>,

    /// 事件回调列表
    event_callbacks: Vec<RuntimeEventCallback>,

    /// 是否已取消
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

impl AgentRuntime {
    /// 创建新的运行时
    pub fn new(config: RuntimeConfig) -> Self {
        let now = Instant::now();
        Self {
            config,
            metrics: Arc::new(Mutex::new(RuntimeMetrics {
                started_at: Utc::now(),
                current_phase: RuntimePhase::Init,
                ..Default::default()
            })),
            start_time: now,
            phase_start: std::sync::Mutex::new(now),
            event_callbacks: Vec::new(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 注册事件回调
    pub fn on_event<F>(&mut self, callback: F)
    where
        F: Fn(&RuntimeEvent) + Send + Sync + 'static,
    {
        self.event_callbacks.push(Box::new(callback));
    }

    /// 触发事件
    fn emit(&self, event: &RuntimeEvent) {
        for cb in &self.event_callbacks {
            cb(event);
        }
    }

    /// 转换阶段
    pub async fn transition_phase(&self, to: RuntimePhase) {
        let from;
        {
            let mut metrics = self.metrics.lock().await;
            from = metrics.current_phase;
            let phase_key = format!("{:?}", from);
            // 取出当前阶段已耗时，并立即重置阶段起点为当前时刻
            let elapsed = {
                let mut phase_start = self.phase_start.lock().expect("phase_start mutex poisoned");
                let elapsed = phase_start.elapsed().as_millis() as u64;
                *phase_start = Instant::now();
                elapsed
            };
            metrics
                .phase_durations
                .entry(phase_key)
                .and_modify(|d| *d = d.saturating_add(elapsed))
                .or_insert(elapsed);
            metrics.current_phase = to;
        }
        let event = RuntimeEvent::PhaseChanged {
            from,
            to,
            timestamp: Utc::now(),
        };
        self.emit(&event);
        debug!("运行时阶段转换: {:?} -> {:?}", from, to);
    }

    /// 记录推理完成
    pub async fn record_inference(
        &self,
        turn: usize,
        input_tokens: u64,
        output_tokens: u64,
        cache_hit_tokens: u64,
        duration_ms: u64,
    ) {
        let mut metrics = self.metrics.lock().await;
        metrics.total_turns = metrics.total_turns.saturating_add(1);
        metrics.total_input_tokens = metrics.total_input_tokens.saturating_add(input_tokens);
        metrics.total_output_tokens = metrics.total_output_tokens.saturating_add(output_tokens);
        metrics.cache_hit_tokens = metrics.cache_hit_tokens.saturating_add(cache_hit_tokens);
        drop(metrics);
        let event = RuntimeEvent::InferenceCompleted {
            turn,
            input_tokens,
            output_tokens,
            duration_ms,
            timestamp: Utc::now(),
        };
        self.emit(&event);
    }

    /// 记录工具调用完成
    pub async fn record_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: &str,
        success: bool,
        duration_ms: u64,
    ) {
        let mut metrics = self.metrics.lock().await;
        metrics.total_tool_calls = metrics.total_tool_calls.saturating_add(1);
        if success {
            metrics.successful_tool_calls = metrics.successful_tool_calls.saturating_add(1);
        } else {
            metrics.failed_tool_calls = metrics.failed_tool_calls.saturating_add(1);
        }
        drop(metrics);
        let event = RuntimeEvent::ToolCallCompleted {
            tool_name: tool_name.to_string(),
            tool_call_id: tool_call_id.to_string(),
            success,
            duration_ms,
            timestamp: Utc::now(),
        };
        self.emit(&event);
    }

    /// 记录上下文压缩
    pub async fn record_compaction(&self, pre_tokens: u64, post_tokens: u64, duration_ms: u64) {
        let mut metrics = self.metrics.lock().await;
        metrics.compaction_count = metrics.compaction_count.saturating_add(1);
        drop(metrics);
        let event = RuntimeEvent::Compaction {
            pre_tokens,
            post_tokens,
            duration_ms,
            timestamp: Utc::now(),
        };
        self.emit(&event);
    }

    /// 记录错误恢复
    pub async fn record_recovery(&self, error: &str, strategy: &str) {
        let mut metrics = self.metrics.lock().await;
        metrics.recovery_count = metrics.recovery_count.saturating_add(1);
        drop(metrics);
        let event = RuntimeEvent::Recovery {
            error: error.to_string(),
            strategy: strategy.to_string(),
            timestamp: Utc::now(),
        };
        self.emit(&event);
    }

    /// 更新进度
    pub async fn update_progress(&self, percent: u8, message: &str) {
        {
            let mut metrics = self.metrics.lock().await;
            metrics.progress_percent = percent.min(100);
            metrics.status_message = message.to_string();
        }
        let event = RuntimeEvent::Progress {
            percent: percent.min(100),
            message: message.to_string(),
            timestamp: Utc::now(),
        };
        self.emit(&event);
    }

    /// 完成运行时
    pub async fn complete(&self, success: bool) -> RuntimeMetrics {
        let final_metrics;
        {
            let mut metrics = self.metrics.lock().await;
            metrics.finished_at = Some(Utc::now());
            metrics.total_duration_ms = self.start_time.elapsed().as_millis() as u64;
            metrics.current_phase = if success {
                RuntimePhase::Completing
            } else {
                RuntimePhase::Error
            };
            final_metrics = metrics.clone();
        }
        let event = RuntimeEvent::Completed {
            success,
            summary: final_metrics.summary(),
            timestamp: Utc::now(),
        };
        self.emit(&event);
        info!("运行时完成: {}", final_metrics.summary());
        final_metrics
    }

    /// 取消运行时
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        info!("运行时已取消");
    }

    /// 检查是否已取消
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 检查是否超时
    pub fn is_timed_out(&self) -> bool {
        if self.config.total_timeout_secs == 0 {
            return false;
        }
        let elapsed = self.start_time.elapsed().as_secs();
        elapsed > self.config.total_timeout_secs
    }

    /// 获取当前阶段
    pub async fn current_phase(&self) -> RuntimePhase {
        self.metrics.lock().await.current_phase
    }

    /// 获取进度
    pub async fn progress(&self) -> (u8, String) {
        let metrics = self.metrics.lock().await;
        (metrics.progress_percent, metrics.status_message.clone())
    }

    /// 获取指标快照
    pub async fn metrics_snapshot(&self) -> RuntimeMetrics {
        let mut metrics = self.metrics.lock().await.clone();
        metrics.total_duration_ms = self.start_time.elapsed().as_millis() as u64;
        metrics
    }

    /// 根据任务复杂度推荐策略
    pub fn recommend_strategy(complexity: TaskComplexity) -> RuntimeStrategy {
        match complexity {
            TaskComplexity::Simple => RuntimeStrategy::Sequential,
            TaskComplexity::Moderate => RuntimeStrategy::Parallel,
            TaskComplexity::Complex => RuntimeStrategy::Swarm,
            TaskComplexity::Unknown => RuntimeStrategy::Adaptive,
        }
    }
}

/// 任务复杂度（用于策略选择）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TaskComplexity {
    Simple,
    Moderate,
    Complex,
    Unknown,
}

// =============================================================================
// 运行时构建器
// =============================================================================

/// 运行时构建器（Builder 模式）
pub struct RuntimeBuilder {
    config: RuntimeConfig,
}

impl RuntimeBuilder {
    pub fn new() -> Self {
        Self {
            config: RuntimeConfig::default(),
        }
    }

    pub fn strategy(mut self, strategy: RuntimeStrategy) -> Self {
        self.config.strategy = strategy;
        self
    }

    pub fn inference_timeout(mut self, secs: u64) -> Self {
        self.config.inference_timeout_secs = secs;
        self
    }

    pub fn total_timeout(mut self, secs: u64) -> Self {
        self.config.total_timeout_secs = secs;
        self
    }

    pub fn max_turns(mut self, turns: usize) -> Self {
        self.config.max_turns = turns;
        self
    }

    pub fn max_parallel_agents(mut self, count: usize) -> Self {
        self.config.max_parallel_agents = count;
        self
    }

    pub fn max_retries(mut self, retries: usize) -> Self {
        self.config.max_retries = retries;
        self
    }

    pub fn progress_tracking(mut self, enabled: bool) -> Self {
        self.config.enable_progress_tracking = enabled;
        self
    }

    pub fn auto_recovery(mut self, enabled: bool) -> Self {
        self.config.enable_auto_recovery = enabled;
        self
    }

    pub fn reflection(mut self, enabled: bool) -> Self {
        self.config.enable_reflection = enabled;
        self
    }

    pub fn build(self) -> AgentRuntime {
        AgentRuntime::new(self.config)
    }
}

impl Default for RuntimeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_runtime_strategy_default() {
        assert_eq!(RuntimeStrategy::default(), RuntimeStrategy::Adaptive);
    }

    #[test]
    fn test_runtime_config_default() {
        let config = RuntimeConfig::default();
        assert_eq!(config.strategy, RuntimeStrategy::Adaptive);
        assert_eq!(config.inference_timeout_secs, 120);
        assert_eq!(config.max_turns, 50);
        assert_eq!(config.max_parallel_agents, 4);
        assert_eq!(config.max_retries, 3);
        assert!(config.enable_progress_tracking);
        assert!(config.enable_auto_recovery);
        assert!(config.enable_reflection);
    }

    #[test]
    fn test_runtime_metrics_default() {
        let metrics = RuntimeMetrics::default();
        assert_eq!(metrics.total_turns, 0);
        assert_eq!(metrics.total_tool_calls, 0);
        assert_eq!(metrics.current_phase, RuntimePhase::Init);
        assert_eq!(metrics.progress_percent, 0);
    }

    #[test]
    fn test_runtime_metrics_token_efficiency() {
        let metrics = RuntimeMetrics {
            total_input_tokens: 1000,
            total_output_tokens: 500,
            ..Default::default()
        };
        assert!((metrics.token_efficiency() - 0.5).abs() < 0.001);
    }

    #[test]
    fn test_runtime_metrics_tool_success_rate() {
        let metrics = RuntimeMetrics {
            total_tool_calls: 10,
            successful_tool_calls: 8,
            failed_tool_calls: 2,
            ..Default::default()
        };
        assert!((metrics.tool_success_rate() - 0.8).abs() < 0.001);
    }

    #[test]
    fn test_runtime_metrics_tool_success_rate_zero() {
        let metrics = RuntimeMetrics::default();
        assert_eq!(metrics.tool_success_rate(), 1.0);
    }

    #[test]
    fn test_recommend_strategy() {
        assert_eq!(
            AgentRuntime::recommend_strategy(TaskComplexity::Simple),
            RuntimeStrategy::Sequential
        );
        assert_eq!(
            AgentRuntime::recommend_strategy(TaskComplexity::Moderate),
            RuntimeStrategy::Parallel
        );
        assert_eq!(
            AgentRuntime::recommend_strategy(TaskComplexity::Complex),
            RuntimeStrategy::Swarm
        );
        assert_eq!(
            AgentRuntime::recommend_strategy(TaskComplexity::Unknown),
            RuntimeStrategy::Adaptive
        );
    }

    #[test]
    fn test_runtime_builder() {
        let runtime = RuntimeBuilder::new()
            .strategy(RuntimeStrategy::Parallel)
            .max_turns(100)
            .max_parallel_agents(8)
            .progress_tracking(false)
            .build();

        assert_eq!(runtime.config.strategy, RuntimeStrategy::Parallel);
        assert_eq!(runtime.config.max_turns, 100);
        assert_eq!(runtime.config.max_parallel_agents, 8);
        assert!(!runtime.config.enable_progress_tracking);
    }

    #[tokio::test]
    async fn test_runtime_lifecycle() {
        let runtime = AgentRuntime::new(RuntimeConfig::default());

        assert_eq!(runtime.current_phase().await, RuntimePhase::Init);

        runtime.transition_phase(RuntimePhase::Planning).await;
        assert_eq!(runtime.current_phase().await, RuntimePhase::Planning);

        runtime.record_inference(1, 100, 50, 30, 500).await;
        let metrics = runtime.metrics_snapshot().await;
        assert_eq!(metrics.total_turns, 1);
        assert_eq!(metrics.total_input_tokens, 100);
        assert_eq!(metrics.total_output_tokens, 50);
        assert_eq!(metrics.cache_hit_tokens, 30);
        assert!((metrics.cache_hit_rate() - 0.3).abs() < 1e-9);

        runtime
            .record_tool_call("read_file", "call_1", true, 100)
            .await;
        let metrics = runtime.metrics_snapshot().await;
        assert_eq!(metrics.total_tool_calls, 1);
        assert_eq!(metrics.successful_tool_calls, 1);

        runtime.record_compaction(5000, 2000, 50).await;
        let metrics = runtime.metrics_snapshot().await;
        assert_eq!(metrics.compaction_count, 1);

        runtime.record_recovery("connection error", "retry").await;
        let metrics = runtime.metrics_snapshot().await;
        assert_eq!(metrics.recovery_count, 1);

        runtime.update_progress(50, "处理中").await;
        let (pct, msg) = runtime.progress().await;
        assert_eq!(pct, 50);
        assert_eq!(msg, "处理中");

        let final_metrics = runtime.complete(true).await;
        assert!(final_metrics.finished_at.is_some());
        // total_duration_ms 可能为 0（测试执行太快），不做严格断言
    }

    #[tokio::test]
    async fn test_runtime_cancel() {
        let runtime = AgentRuntime::new(RuntimeConfig::default());
        assert!(!runtime.is_cancelled());

        runtime.cancel();
        assert!(runtime.is_cancelled());
    }

    #[tokio::test]
    async fn test_runtime_timeout() {
        let config = RuntimeConfig {
            total_timeout_secs: 0, // 无限制
            ..Default::default()
        };
        let runtime = AgentRuntime::new(config);
        assert!(!runtime.is_timed_out());

        let config = RuntimeConfig {
            total_timeout_secs: 3600, // 1小时
            ..Default::default()
        };
        let runtime = AgentRuntime::new(config);
        assert!(!runtime.is_timed_out());
    }
}
