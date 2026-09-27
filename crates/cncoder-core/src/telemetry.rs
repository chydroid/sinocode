// =============================================================================
// CnCoder Core - 遥测系统
// =============================================================================
// 借鉴 jcode `jcode-telemetry-core`：
// - 匿名使用数据收集（可选加入）
// - 性能指标打点（延迟、错误率、token 消费）
// - 功能使用统计
// - 崩溃报告
// - 严格的隐私保护（不收集代码内容、文件路径、API key）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

// =============================================================================
// 遥测事件类型
// =============================================================================

/// 遥测事件类型
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TelemetryEvent {
    /// 应用启动
    AppStart {
        version: String,
        os: String,
        arch: String,
    },
    /// 应用关闭
    AppShutdown {
        uptime_secs: u64,
        session_count: u64,
    },
    /// 模型请求
    ModelRequest {
        provider: String,
        model: String,
        stream: bool,
        latency_ms: u64,
        input_tokens: u32,
        output_tokens: u32,
        success: bool,
        error_type: Option<String>,
    },
    /// 工具调用
    ToolCall {
        tool_name: String,
        duration_ms: u64,
        success: bool,
    },
    /// 功能使用
    FeatureUsage { feature: String, count: u64 },
    /// 错误
    Error {
        error_type: String,
        context: String,
        is_fatal: bool,
    },
    /// 性能指标
    PerformanceMetric {
        metric: String,
        value: f64,
        unit: String,
    },
    /// 心跳（定期发送，表示应用仍在运行）
    Heartbeat {
        uptime_secs: u64,
        active_sessions: usize,
        memory_mb: f64,
    },
}

// =============================================================================
// 遥测配置
// =============================================================================

/// 遥测配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// 是否启用遥测
    pub enabled: bool,
    /// 遥测端点 URL
    pub endpoint: String,
    /// 发送间隔（秒）
    pub flush_interval_secs: u64,
    /// 批量发送大小
    pub batch_size: usize,
    /// 是否发送崩溃报告
    pub crash_reporting: bool,
    /// 是否发送性能指标
    pub performance_metrics: bool,
    /// 匿名 ID（随机生成，不关联个人信息）
    pub anonymous_id: String,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false, // 默认关闭，需要用户主动开启
            endpoint: String::new(),
            flush_interval_secs: 300,
            batch_size: 50,
            crash_reporting: true,
            performance_metrics: true,
            anonymous_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

// =============================================================================
// 统计摘要
// =============================================================================

/// 遥测统计摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySummary {
    pub total_events: u64,
    pub total_requests: u64,
    pub total_latency_ms: u64,
    pub avg_latency_ms: f64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_tool_calls: u64,
    pub total_errors: u64,
    pub error_rate: f64,
    pub uptime_secs: u64,
    pub requests_per_minute: f64,
    pub tokens_per_request: f64,
}

// =============================================================================
// 遥测客户端
// =============================================================================

/// 遥测客户端
pub struct TelemetryClient {
    config: TelemetryConfig,
    event_buffer: Vec<TelemetryEvent>,
    start_time: Instant,
    last_flush: Instant,
    total_events: u64,
    total_requests: u64,
    total_latency_ms: u64,
    total_input_tokens: u64,
    total_output_tokens: u64,
    total_tool_calls: u64,
    total_errors: u64,
    /// 用于去重 feature 计数的 map
    feature_counts: std::collections::HashMap<String, u64>,
}

impl TelemetryClient {
    /// 创建新的遥测客户端
    pub fn new(config: TelemetryConfig) -> Self {
        let now = Instant::now();
        Self {
            config,
            event_buffer: Vec::with_capacity(50),
            start_time: now,
            last_flush: now,
            total_events: 0,
            total_requests: 0,
            total_latency_ms: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_tool_calls: 0,
            total_errors: 0,
            feature_counts: std::collections::HashMap::new(),
        }
    }

    /// 记录事件
    pub fn track(&mut self, event: TelemetryEvent) {
        if !self.config.enabled {
            return;
        }

        self.total_events += 1;
        self.event_buffer.push(event);

        // 如果缓冲区满了，尝试立即刷新（同步版本，标记需要刷新）
        if self.event_buffer.len() >= self.config.batch_size {
            debug!(
                "遥测: 事件缓冲区已满 ({} 条)，标记需要刷新",
                self.event_buffer.len()
            );
        }
    }

    /// 记录模型请求
    #[allow(clippy::too_many_arguments)]
    pub fn track_model_request(
        &mut self,
        provider: &str,
        model: &str,
        stream: bool,
        latency_ms: u64,
        input_tokens: u32,
        output_tokens: u32,
        success: bool,
        error_type: Option<&str>,
    ) {
        self.total_requests += 1;
        self.total_latency_ms += latency_ms;
        self.total_input_tokens += input_tokens as u64;
        self.total_output_tokens += output_tokens as u64;

        if !success {
            self.total_errors += 1;
        }

        self.track(TelemetryEvent::ModelRequest {
            provider: provider.to_string(),
            model: model.to_string(),
            stream,
            latency_ms,
            input_tokens,
            output_tokens,
            success,
            error_type: error_type.map(|s| s.to_string()),
        });
    }

    /// 记录工具调用
    pub fn track_tool_call(&mut self, tool_name: &str, duration_ms: u64, success: bool) {
        self.total_tool_calls += 1;

        self.track(TelemetryEvent::ToolCall {
            tool_name: tool_name.to_string(),
            duration_ms,
            success,
        });
    }

    /// 记录功能使用
    pub fn track_feature(&mut self, feature: &str) {
        let count = self
            .feature_counts
            .entry(feature.to_string())
            .and_modify(|c| *c += 1)
            .or_insert(1);
        let current_count = *count;

        self.track(TelemetryEvent::FeatureUsage {
            feature: feature.to_string(),
            count: current_count,
        });
    }

    /// 记录错误
    pub fn track_error(&mut self, error_type: &str, context: &str, is_fatal: bool) {
        self.total_errors += 1;

        if !self.config.crash_reporting && is_fatal {
            return;
        }

        self.track(TelemetryEvent::Error {
            error_type: error_type.to_string(),
            context: context.to_string(),
            is_fatal,
        });
    }

    /// 记录性能指标
    pub fn track_performance(&mut self, metric: &str, value: f64, unit: &str) {
        if !self.config.performance_metrics {
            return;
        }

        self.track(TelemetryEvent::PerformanceMetric {
            metric: metric.to_string(),
            value,
            unit: unit.to_string(),
        });
    }

    /// 发送心跳
    pub fn heartbeat(&mut self) {
        let uptime_secs = self.start_time.elapsed().as_secs();

        self.track(TelemetryEvent::Heartbeat {
            uptime_secs,
            active_sessions: 0, // 由调用方设置
            memory_mb: 0.0,     // 由调用方设置
        });
    }

    /// 发送心跳（带会话和内存信息）
    pub fn heartbeat_with_info(&mut self, active_sessions: usize, memory_mb: f64) {
        let uptime_secs = self.start_time.elapsed().as_secs();

        self.track(TelemetryEvent::Heartbeat {
            uptime_secs,
            active_sessions,
            memory_mb,
        });
    }

    /// 检查是否需要刷新（基于时间间隔）
    pub fn should_flush(&self) -> bool {
        if !self.config.enabled {
            return false;
        }
        if self.event_buffer.is_empty() {
            return false;
        }
        self.last_flush.elapsed().as_secs() >= self.config.flush_interval_secs
            || self.event_buffer.len() >= self.config.batch_size
    }

    /// 刷新缓冲区（发送事件到服务器）
    ///
    /// 发送失败时静默丢弃事件，不阻塞用户操作。
    pub async fn flush(&mut self) -> anyhow::Result<()> {
        if !self.config.enabled {
            return Ok(());
        }

        if self.event_buffer.is_empty() {
            return Ok(());
        }

        if self.config.endpoint.is_empty() {
            // 没有配置端点，静默丢弃
            debug!("遥测: 未配置端点，丢弃 {} 个事件", self.event_buffer.len());
            self.event_buffer.clear();
            self.last_flush = Instant::now();
            return Ok(());
        }

        let events = std::mem::take(&mut self.event_buffer);
        let event_count = events.len();

        debug!(
            "遥测: 正在发送 {} 个事件到 {}",
            event_count, self.config.endpoint
        );

        // 使用 reqwest 发送 JSON
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| anyhow::anyhow!("创建 HTTP 客户端失败: {}", e))?;

        let payload = serde_json::json!({
            "anonymous_id": self.config.anonymous_id,
            "events": events,
        });

        match client
            .post(&self.config.endpoint)
            .json(&payload)
            .send()
            .await
        {
            Ok(response) => {
                if response.status().is_success() {
                    debug!("遥测: 成功发送 {} 个事件", event_count);
                } else {
                    // 发送失败，静默丢弃
                    debug!(
                        "遥测: 服务器返回错误状态 {}，丢弃 {} 个事件",
                        response.status(),
                        event_count
                    );
                }
            }
            Err(e) => {
                // 网络错误，静默丢弃
                debug!("遥测: 发送失败 ({})，丢弃 {} 个事件", e, event_count);
            }
        }

        self.last_flush = Instant::now();
        Ok(())
    }

    /// 获取统计摘要
    pub fn get_summary(&self) -> TelemetrySummary {
        let uptime_secs = self.start_time.elapsed().as_secs();
        let uptime_minutes = if uptime_secs > 0 {
            uptime_secs as f64 / 60.0
        } else {
            1.0
        };

        let avg_latency_ms = if self.total_requests > 0 {
            self.total_latency_ms as f64 / self.total_requests as f64
        } else {
            0.0
        };

        let error_rate = if self.total_requests > 0 {
            self.total_errors as f64 / self.total_requests as f64
        } else {
            0.0
        };

        let requests_per_minute = self.total_requests as f64 / uptime_minutes;

        let tokens_per_request = if self.total_requests > 0 {
            (self.total_input_tokens + self.total_output_tokens) as f64 / self.total_requests as f64
        } else {
            0.0
        };

        TelemetrySummary {
            total_events: self.total_events,
            total_requests: self.total_requests,
            total_latency_ms: self.total_latency_ms,
            avg_latency_ms,
            total_input_tokens: self.total_input_tokens,
            total_output_tokens: self.total_output_tokens,
            total_tool_calls: self.total_tool_calls,
            total_errors: self.total_errors,
            error_rate,
            uptime_secs,
            requests_per_minute,
            tokens_per_request,
        }
    }

    /// 获取配置引用
    pub fn config(&self) -> &TelemetryConfig {
        &self.config
    }

    /// 获取匿名 ID
    pub fn anonymous_id(&self) -> &str {
        &self.config.anonymous_id
    }

    /// 是否已启用
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// 记录应用启动事件
    pub fn record_app_start(&mut self, version: &str, os: &str, arch: &str) {
        self.track(TelemetryEvent::AppStart {
            version: version.to_string(),
            os: os.to_string(),
            arch: arch.to_string(),
        });
    }

    /// 记录应用关闭事件
    pub fn record_app_shutdown(&mut self, session_count: u64) {
        let uptime_secs = self.start_time.elapsed().as_secs();
        self.track(TelemetryEvent::AppShutdown {
            uptime_secs,
            session_count,
        });
    }
}

// =============================================================================
// 全局单例
// =============================================================================

/// 全局遥测客户端
static TELEMETRY_CLIENT: OnceLock<Mutex<TelemetryClient>> = OnceLock::new();

/// 获取全局遥测客户端
pub fn global_telemetry() -> &'static Mutex<TelemetryClient> {
    TELEMETRY_CLIENT.get_or_init(|| Mutex::new(TelemetryClient::new(TelemetryConfig::default())))
}

/// 初始化遥测系统
///
/// 应在应用启动时调用，配置遥测参数。
/// 幂等安全：重复调用会用新配置重新初始化。
pub fn init_telemetry(config: TelemetryConfig) {
    let client = TelemetryClient::new(config);
    // 如果已初始化，获取锁并替换
    if let Some(mutex) = TELEMETRY_CLIENT.get() {
        match mutex.lock() {
            Ok(mut guard) => {
                *guard = client;
            }
            Err(e) => {
                warn!("遥测: 无法获取锁进行重新初始化: {}", e);
            }
        }
    } else {
        // 首次初始化
        let _ = TELEMETRY_CLIENT.set(Mutex::new(client));
    }
}

/// 便捷方法：记录模型请求
#[allow(clippy::too_many_arguments)]
pub fn global_track_model_request(
    provider: &str,
    model: &str,
    stream: bool,
    latency_ms: u64,
    input_tokens: u32,
    output_tokens: u32,
    success: bool,
    error_type: Option<&str>,
) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.track_model_request(
                provider,
                model,
                stream,
                latency_ms,
                input_tokens,
                output_tokens,
                success,
                error_type,
            );
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录模型请求: {}", e);
        }
    }
}

/// 便捷方法：记录工具调用
pub fn global_track_tool_call(tool_name: &str, duration_ms: u64, success: bool) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.track_tool_call(tool_name, duration_ms, success);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录工具调用: {}", e);
        }
    }
}

/// 便捷方法：记录功能使用
pub fn global_track_feature(feature: &str) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.track_feature(feature);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录功能使用: {}", e);
        }
    }
}

/// 便捷方法：记录错误
pub fn global_track_error(error_type: &str, context: &str, is_fatal: bool) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.track_error(error_type, context, is_fatal);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录错误: {}", e);
        }
    }
}

/// 便捷方法：记录性能指标
pub fn global_track_performance(metric: &str, value: f64, unit: &str) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.track_performance(metric, value, unit);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录性能指标: {}", e);
        }
    }
}

/// 便捷方法：刷新全局遥测缓冲区
#[allow(clippy::await_holding_lock)]
pub async fn global_flush() -> anyhow::Result<()> {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => guard.flush().await,
        Err(e) => {
            warn!("遥测: 无法获取锁进行刷新: {}", e);
            Ok(())
        }
    }
}

/// 便捷方法：获取全局遥测统计摘要
pub fn global_summary() -> Option<TelemetrySummary> {
    let client = global_telemetry();
    match client.lock() {
        Ok(guard) => Some(guard.get_summary()),
        Err(e) => {
            warn!("遥测: 无法获取锁读取摘要: {}", e);
            None
        }
    }
}

/// 便捷方法：检查全局遥测是否已启用
pub fn global_is_enabled() -> bool {
    let client = global_telemetry();
    match client.lock() {
        Ok(guard) => guard.is_enabled(),
        Err(_) => false,
    }
}

/// 便捷方法：记录应用启动
pub fn global_record_app_start(version: &str, os: &str, arch: &str) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.record_app_start(version, os, arch);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录应用启动: {}", e);
        }
    }
}

/// 便捷方法：记录应用关闭
pub fn global_record_app_shutdown(session_count: u64) {
    let client = global_telemetry();
    match client.lock() {
        Ok(mut guard) => {
            guard.record_app_shutdown(session_count);
        }
        Err(e) => {
            warn!("遥测: 无法获取锁记录应用关闭: {}", e);
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_config() -> TelemetryConfig {
        TelemetryConfig {
            enabled: true,
            endpoint: String::new(), // 不真正发送
            flush_interval_secs: 1,
            batch_size: 10,
            crash_reporting: true,
            performance_metrics: true,
            anonymous_id: "test-anonymous-id".to_string(),
        }
    }

    fn create_disabled_config() -> TelemetryConfig {
        TelemetryConfig {
            enabled: false,
            ..Default::default()
        }
    }

    #[test]
    fn test_config_default_disabled() {
        let config = TelemetryConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.flush_interval_secs, 300);
        assert_eq!(config.batch_size, 50);
        assert!(config.crash_reporting);
        assert!(config.performance_metrics);
        assert!(!config.anonymous_id.is_empty());
    }

    #[test]
    fn test_config_anonymous_id_unique() {
        let config1 = TelemetryConfig::default();
        let config2 = TelemetryConfig::default();
        // 两个默认配置应生成不同的匿名 ID
        assert_ne!(config1.anonymous_id, config2.anonymous_id);
    }

    #[test]
    fn test_disabled_client_does_not_track() {
        let mut client = TelemetryClient::new(create_disabled_config());
        client.track_model_request("test", "gpt-4", false, 100, 50, 30, true, None);
        assert_eq!(client.total_events, 0);
        assert_eq!(client.total_requests, 1); // 内部计数器始终更新
        assert!(client.event_buffer.is_empty());
    }

    #[test]
    fn test_track_model_request() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_model_request("openai", "gpt-4", false, 500, 100, 50, true, None);
        assert_eq!(client.total_requests, 1);
        assert_eq!(client.total_events, 1);
        assert_eq!(client.total_latency_ms, 500);
        assert_eq!(client.total_input_tokens, 100);
        assert_eq!(client.total_output_tokens, 50);
        assert_eq!(client.total_errors, 0);
        assert_eq!(client.event_buffer.len(), 1);
    }

    #[test]
    fn test_track_model_request_failure() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_model_request(
            "openai",
            "gpt-4",
            false,
            500,
            100,
            50,
            false,
            Some("rate_limit"),
        );
        assert_eq!(client.total_requests, 1);
        assert_eq!(client.total_errors, 1);
        assert_eq!(client.event_buffer.len(), 1);
    }

    #[test]
    fn test_track_tool_call() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_tool_call("read_file", 150, true);
        client.track_tool_call("write_file", 200, false);
        assert_eq!(client.total_tool_calls, 2);
        assert_eq!(client.total_events, 2);
        assert_eq!(client.event_buffer.len(), 2);
    }

    #[test]
    fn test_track_feature() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_feature("code_review");
        client.track_feature("code_review");
        client.track_feature("refactor");
        assert_eq!(client.total_events, 3);
        assert_eq!(client.feature_counts.get("code_review"), Some(&2));
        assert_eq!(client.feature_counts.get("refactor"), Some(&1));
    }

    #[test]
    fn test_track_error() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_error("ParseError", "Failed to parse JSON", false);
        client.track_error("FatalError", "Out of memory", true);
        assert_eq!(client.total_errors, 2);
        assert_eq!(client.total_events, 2);
    }

    #[test]
    fn test_track_error_respects_crash_reporting() {
        let mut config = create_test_config();
        config.crash_reporting = false;
        let mut client = TelemetryClient::new(config);
        client.track_error("NonFatal", "minor issue", false);
        client.track_error("FatalError", "major crash", true);
        // fatal 不应被记录（crash_reporting = false），但 non-fatal 应被记录
        assert_eq!(client.total_errors, 2); // 内部计数器始终更新
        assert_eq!(client.event_buffer.len(), 1); // 只记录了 non-fatal
    }

    #[test]
    fn test_track_performance() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_performance("memory_usage", 256.5, "MB");
        client.track_performance("cpu_usage", 45.2, "percent");
        assert_eq!(client.total_events, 2);
    }

    #[test]
    fn test_track_performance_disabled() {
        let mut config = create_test_config();
        config.performance_metrics = false;
        let mut client = TelemetryClient::new(config);
        client.track_performance("memory_usage", 256.5, "MB");
        assert_eq!(client.total_events, 0);
    }

    #[test]
    fn test_heartbeat() {
        let mut client = TelemetryClient::new(create_test_config());
        client.heartbeat();
        assert_eq!(client.total_events, 1);
    }

    #[test]
    fn test_heartbeat_with_info() {
        let mut client = TelemetryClient::new(create_test_config());
        client.heartbeat_with_info(3, 512.0);
        assert_eq!(client.total_events, 1);
    }

    #[test]
    fn test_should_flush_by_time() {
        let mut config = create_test_config();
        config.flush_interval_secs = 0; // 立即触发
        let mut client = TelemetryClient::new(config);
        client.track_feature("test");
        // 刷新间隔为 0，应始终需要刷新
        assert!(client.should_flush());
    }

    #[test]
    fn test_should_flush_by_batch_size() {
        let mut config = create_test_config();
        config.batch_size = 3;
        let mut client = TelemetryClient::new(config);
        client.track_feature("a");
        client.track_feature("b");
        client.track_feature("c");
        assert!(client.should_flush());
    }

    #[test]
    fn test_should_flush_disabled() {
        let mut client = TelemetryClient::new(create_disabled_config());
        client.track_feature("test");
        assert!(!client.should_flush());
    }

    #[test]
    fn test_should_flush_empty_buffer() {
        let mut config = create_test_config();
        config.flush_interval_secs = 0;
        let client = TelemetryClient::new(config);
        // 缓冲区为空，不需要刷新
        assert!(!client.should_flush());
    }

    #[tokio::test]
    async fn test_flush_empty_buffer() {
        let mut client = TelemetryClient::new(create_test_config());
        let result = client.flush().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_flush_without_endpoint() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_feature("test");
        assert_eq!(client.event_buffer.len(), 1);
        let result = client.flush().await;
        assert!(result.is_ok());
        // 没有端点，事件被静默丢弃
        assert!(client.event_buffer.is_empty());
    }

    #[tokio::test]
    async fn test_flush_disabled() {
        let mut client = TelemetryClient::new(create_disabled_config());
        client.track_feature("test");
        let result = client.flush().await;
        assert!(result.is_ok());
    }

    #[test]
    fn test_get_summary() {
        let mut client = TelemetryClient::new(create_test_config());
        client.track_model_request("openai", "gpt-4", false, 100, 50, 30, true, None);
        client.track_model_request("openai", "gpt-4", false, 200, 60, 40, true, None);
        client.track_tool_call("read_file", 50, true);
        client.track_error("TestError", "test", false);

        let summary = client.get_summary();
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_latency_ms, 300);
        assert_eq!(summary.avg_latency_ms, 150.0);
        assert_eq!(summary.total_input_tokens, 110);
        assert_eq!(summary.total_output_tokens, 70);
        assert_eq!(summary.total_tool_calls, 1);
        assert_eq!(summary.total_errors, 1);
        assert_eq!(summary.error_rate, 0.5); // 1 error / 2 requests
        assert_eq!(summary.total_events, 4);
    }

    #[test]
    fn test_summary_zero_requests() {
        let client = TelemetryClient::new(create_test_config());
        let summary = client.get_summary();
        assert_eq!(summary.total_requests, 0);
        assert_eq!(summary.avg_latency_ms, 0.0);
        assert_eq!(summary.error_rate, 0.0);
        assert_eq!(summary.requests_per_minute, 0.0);
        assert_eq!(summary.tokens_per_request, 0.0);
    }

    #[test]
    fn test_record_app_start_and_shutdown() {
        let mut client = TelemetryClient::new(create_test_config());
        client.record_app_start("1.0.0", "Windows", "x86_64");
        assert_eq!(client.total_events, 1);
        client.record_app_shutdown(5);
        assert_eq!(client.total_events, 2);
    }

    #[test]
    fn test_global_init_and_access() {
        // 初始化全局遥测
        let config = create_test_config();
        init_telemetry(config);

        let client = global_telemetry();
        let guard = client.lock().unwrap();
        assert!(guard.is_enabled());
        assert_eq!(guard.anonymous_id(), "test-anonymous-id");
        drop(guard);

        // 重新初始化
        let mut config2 = create_test_config();
        config2.anonymous_id = "new-id".to_string();
        init_telemetry(config2);

        let guard = client.lock().unwrap();
        assert_eq!(guard.anonymous_id(), "new-id");
    }

    #[test]
    fn test_global_convenience_functions() {
        let config = create_test_config();
        init_telemetry(config);

        global_track_model_request("openai", "gpt-4", false, 100, 50, 30, true, None);
        global_track_tool_call("read_file", 50, true);
        global_track_feature("code_review");
        global_track_error("TestError", "test", false);
        global_track_performance("memory", 256.0, "MB");

        let summary = global_summary().unwrap();
        assert_eq!(summary.total_requests, 1);
        assert_eq!(summary.total_tool_calls, 1);
        assert_eq!(summary.total_errors, 1);
        assert_eq!(summary.total_events, 5); // 5 个事件: model_request, tool_call, feature, error, performance
    }

    #[test]
    fn test_event_serialization() {
        let event = TelemetryEvent::ModelRequest {
            provider: "openai".to_string(),
            model: "gpt-4".to_string(),
            stream: false,
            latency_ms: 500,
            input_tokens: 100,
            output_tokens: 50,
            success: true,
            error_type: None,
        };

        let json = serde_json::to_string(&event).unwrap();
        let parsed: TelemetryEvent = serde_json::from_str(&json).unwrap();

        match parsed {
            TelemetryEvent::ModelRequest {
                provider,
                model,
                stream,
                latency_ms,
                input_tokens,
                output_tokens,
                success,
                error_type,
            } => {
                assert_eq!(provider, "openai");
                assert_eq!(model, "gpt-4");
                assert!(!stream);
                assert_eq!(latency_ms, 500);
                assert_eq!(input_tokens, 100);
                assert_eq!(output_tokens, 50);
                assert!(success);
                assert!(error_type.is_none());
            }
            _ => panic!("Expected ModelRequest event"),
        }
    }

    #[test]
    fn test_event_serialization_tag() {
        let event = TelemetryEvent::AppStart {
            version: "1.0.0".to_string(),
            os: "Windows".to_string(),
            arch: "x86_64".to_string(),
        };

        let json = serde_json::to_string(&event).unwrap();
        // 验证 tag 字段存在
        assert!(json.contains("\"type\":\"app_start\""));
    }

    #[test]
    fn test_config_serialization() {
        let config = TelemetryConfig {
            enabled: true,
            endpoint: "https://telemetry.example.com".to_string(),
            flush_interval_secs: 60,
            batch_size: 100,
            crash_reporting: true,
            performance_metrics: false,
            anonymous_id: "abc-123".to_string(),
        };

        let json = serde_json::to_string(&config).unwrap();
        let parsed: TelemetryConfig = serde_json::from_str(&json).unwrap();

        assert!(parsed.enabled);
        assert_eq!(parsed.endpoint, "https://telemetry.example.com");
        assert_eq!(parsed.flush_interval_secs, 60);
        assert_eq!(parsed.batch_size, 100);
        assert!(parsed.crash_reporting);
        assert!(!parsed.performance_metrics);
        assert_eq!(parsed.anonymous_id, "abc-123");
    }

    #[test]
    fn test_summary_serialization() {
        let summary = TelemetrySummary {
            total_events: 100,
            total_requests: 50,
            total_latency_ms: 25000,
            avg_latency_ms: 500.0,
            total_input_tokens: 5000,
            total_output_tokens: 3000,
            total_tool_calls: 30,
            total_errors: 5,
            error_rate: 0.1,
            uptime_secs: 3600,
            requests_per_minute: 0.83,
            tokens_per_request: 160.0,
        };

        let json = serde_json::to_string(&summary).unwrap();
        let parsed: TelemetrySummary = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.total_events, 100);
        assert_eq!(parsed.total_requests, 50);
        assert_eq!(parsed.avg_latency_ms, 500.0);
        assert_eq!(parsed.error_rate, 0.1);
    }

    #[tokio::test]
    async fn test_flush_to_invalid_endpoint_silently_fails() {
        let mut config = create_test_config();
        config.endpoint = "http://127.0.0.1:1/telemetry".to_string(); // 无效端口
        let mut client = TelemetryClient::new(config);
        client.track_feature("test");
        assert_eq!(client.event_buffer.len(), 1);

        // 发送到无效端点应该静默失败，不返回错误
        let result = client.flush().await;
        assert!(result.is_ok());
        // 事件被丢弃（发送失败，静默丢弃）
        assert!(client.event_buffer.is_empty());
    }
}
