// =============================================================================
// SinoCode Models - Provider Doctor（Provider 诊断工具）
// =============================================================================
// 设计，实现 Provider 诊断和监控工具。
//
// 核心能力：
// 1. 连接诊断：测试各 Provider 的连接可用性
// 2. 延迟测量：测量各 Provider 的响应延迟
// 3. 健康报告：生成包含所有指标的综合诊断报告
// 4. 错误分析：聚合和分析错误模式
// 5. 模型列表：查询各 Provider 支持的模型列表
//
// 与现有模块的关系：
//   - provider_health.rs：per-provider 健康状态跟踪
//   - provider_activity.rs：per-provider 消费账本
//   - failover.rs：故障转移决策
//   - 本模块：诊断和报告生成，供 CLI 和 GUI 使用
// =============================================================================

use crate::provider::ModelProvider;
use crate::provider_health::{ProviderHealthRecord, ProviderHealthState};
use crate::types::{ChatMessage, ChatRequest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Instant;

// =============================================================================
// 诊断类型
// =============================================================================

/// 诊断严重级别
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLevel {
    /// 正常
    Ok,
    /// 警告
    Warning,
    /// 错误
    Error,
    /// 严重
    Critical,
}

impl DiagnosticLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Critical => "critical",
        }
    }
}

/// 诊断项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticItem {
    /// 诊断项名称
    pub name: String,
    /// 严重级别
    pub level: DiagnosticLevel,
    /// 诊断消息
    pub message: String,
    /// 建议措施
    pub suggestion: Option<String>,
    /// 测量值（如延迟、错误率等）
    pub metrics: Option<HashMap<String, f64>>,
}

/// 连接测试结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionTestResult {
    /// 是否成功
    pub success: bool,
    /// 延迟（毫秒）
    pub latency_ms: u64,
    /// 错误信息（如果失败）
    pub error: Option<String>,
    /// 模型返回的响应摘要
    pub response_preview: Option<String>,
}

/// 延迟统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatencyStats {
    /// 最小延迟（毫秒）
    pub min_ms: u64,
    /// 最大延迟（毫秒）
    pub max_ms: u64,
    /// 平均延迟（毫秒）
    pub avg_ms: f64,
    /// 中位数延迟（毫秒）
    pub median_ms: u64,
    /// P95 延迟（毫秒）
    pub p95_ms: u64,
    /// P99 延迟（毫秒）
    pub p99_ms: u64,
    /// 样本数量
    pub sample_count: usize,
}

/// 错误统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorStats {
    /// 总错误次数
    pub total_errors: u64,
    /// 错误率（百分比）
    pub error_rate: f64,
    /// 最近错误时间
    pub last_error_at: Option<String>,
    /// 错误类型分布
    pub error_types: HashMap<String, u64>,
}

/// Provider 诊断报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDiagnosticReport {
    /// Provider 名称
    pub provider_name: String,
    /// 诊断时间
    pub timestamp: String,
    /// 整体健康状态
    pub overall_health: ProviderHealthState,
    /// 诊断项列表
    pub items: Vec<DiagnosticItem>,
    /// 连接测试结果
    pub connection_test: Option<ConnectionTestResult>,
    /// 延迟统计
    pub latency_stats: Option<LatencyStats>,
    /// 错误统计
    pub error_stats: Option<ErrorStats>,
    /// 总体评分（0-100）
    pub score: u32,
}

/// 综合诊断报告（包含所有 Provider）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComprehensiveDiagnosticReport {
    /// 诊断时间
    pub timestamp: String,
    /// 各 Provider 的诊断报告
    pub providers: Vec<ProviderDiagnosticReport>,
    /// 总体评分
    pub overall_score: u32,
    /// 建议措施
    pub recommendations: Vec<String>,
}

// =============================================================================
// Provider Doctor
// =============================================================================

/// Provider Doctor
///
/// 负责诊断 Provider 的健康状态，生成诊断报告。
pub struct ProviderDoctor {
    /// 延迟历史记录（provider_name -> Vec<latency_ms>）
    latency_history: HashMap<String, Vec<u64>>,
    /// 错误历史记录（provider_name -> Vec<(error_type, timestamp)>）
    error_history: HashMap<String, Vec<(String, String)>>,
    /// 最大保留的延迟样本数
    max_latency_samples: usize,
    /// 最大保留的错误样本数
    max_error_samples: usize,
}

impl ProviderDoctor {
    /// 创建新的 Provider Doctor
    pub fn new() -> Self {
        Self {
            latency_history: HashMap::new(),
            error_history: HashMap::new(),
            max_latency_samples: 1000,
            max_error_samples: 500,
        }
    }

    /// 记录延迟
    pub fn record_latency(&mut self, provider_name: &str, latency_ms: u64) {
        self.latency_history
            .entry(provider_name.to_string())
            .or_default()
            .push(latency_ms);
        // 保持样本数在限制内
        if let Some(history) = self.latency_history.get_mut(provider_name) {
            if history.len() > self.max_latency_samples {
                history.drain(0..history.len() - self.max_latency_samples);
            }
        }
    }

    /// 记录错误
    pub fn record_error(&mut self, provider_name: &str, error_type: &str) {
        let timestamp = chrono::Utc::now().to_rfc3339();
        self.error_history
            .entry(provider_name.to_string())
            .or_default()
            .push((error_type.to_string(), timestamp));
        if let Some(history) = self.error_history.get_mut(provider_name) {
            if history.len() > self.max_error_samples {
                history.drain(0..history.len() - self.max_error_samples);
            }
        }
    }

    /// 测试单个 Provider 的连接
    pub async fn test_connection(
        &self,
        provider: &dyn ModelProvider,
        _provider_name: &str,
        model: &str,
    ) -> ConnectionTestResult {
        let start = Instant::now();
        let test_message = ChatMessage::user("ping");
        let messages = vec![test_message];

        // v1.0.442：**必须传真实模型名**。
        //
        // 【原缺陷】这里写的是 `model: String::new()`，发出去的请求模型名为空，
        // 服务端一律回 400 `Requested model  not supported`（注意报错里模型名是空的）。
        // 之所以一直没暴露：本模块从未在 lib.rs 注册（死代码），没人调用过它；
        // v1.0.442 把它导出给 CLI 的 `provider test` 后，第一次真跑就撞上了。
        //
        // 模型名由调用方从 provider 配置的 `model` 字段取 —— 不同 provider
        // 的模型名差异极大（"GLM-5.3-Flash" / "z-ai/glm-5.3-prime" / …），
        // 这里硬编码任何值都不可能对。
        let model = if model.trim().is_empty() {
            String::new()
        } else {
            model.trim().to_string()
        };

        match provider
            .chat(ChatRequest {
                messages,
                model,
                temperature: Some(0.0),
                max_tokens: Some(10),
                stream: None,
                tools: None,
                tool_choice: None,
                stop: None,
                extended_thinking: None,
                reasoning_effort: None,
                cancel_token: None,
                prompt_cache_key: None,
                structured_output: None,
            })
            .await
        {
            Ok(response) => {
                let latency = start.elapsed().as_millis() as u64;
                let preview = response
                    .choices
                    .first()
                    .and_then(|c| c.message.content.as_text().chars().next())
                    .map(|_| {
                        response
                            .choices
                            .first()
                            .map(|c| c.message.content.as_text())
                            .unwrap_or_default()
                            .chars()
                            .take(100)
                            .collect::<String>()
                    });
                ConnectionTestResult {
                    success: true,
                    latency_ms: latency,
                    error: None,
                    response_preview: preview.filter(|p| !p.is_empty()),
                }
            }
            Err(e) => {
                let latency = start.elapsed().as_millis() as u64;
                ConnectionTestResult {
                    success: false,
                    latency_ms: latency,
                    error: Some(format!("{}", e)),
                    response_preview: None,
                }
            }
        }
    }

    /// 计算延迟统计
    pub fn compute_latency_stats(&self, provider_name: &str) -> Option<LatencyStats> {
        let history = self.latency_history.get(provider_name)?;
        if history.is_empty() {
            return None;
        }

        let mut sorted = history.clone();
        sorted.sort();

        let min = *sorted.first().unwrap();
        let max = *sorted.last().unwrap();
        let avg = sorted.iter().sum::<u64>() as f64 / sorted.len() as f64;
        let median = sorted[sorted.len() / 2];
        let p95_idx = ((sorted.len() as f64) * 0.95) as usize;
        let p99_idx = ((sorted.len() as f64) * 0.99) as usize;
        let p95 = sorted[p95_idx.min(sorted.len() - 1)];
        let p99 = sorted[p99_idx.min(sorted.len() - 1)];

        Some(LatencyStats {
            min_ms: min,
            max_ms: max,
            avg_ms: avg,
            median_ms: median,
            p95_ms: p95,
            p99_ms: p99,
            sample_count: sorted.len(),
        })
    }

    /// 计算错误统计
    pub fn compute_error_stats(&self, provider_name: &str) -> Option<ErrorStats> {
        let history = self.error_history.get(provider_name)?;
        if history.is_empty() {
            return None;
        }

        let total_errors = history.len() as u64;
        let last_error_at = history.last().map(|(_, ts)| ts.clone());

        let mut error_types: HashMap<String, u64> = HashMap::new();
        for (error_type, _) in history {
            *error_types.entry(error_type.clone()).or_default() += 1;
        }

        // 错误率估算（基于延迟样本数作为总请求数的近似）
        let total_requests = self
            .latency_history
            .get(provider_name)
            .map(|h| h.len())
            .unwrap_or(0)
            + total_errors as usize;
        let error_rate = if total_requests > 0 {
            (total_errors as f64 / total_requests as f64) * 100.0
        } else {
            0.0
        };

        Some(ErrorStats {
            total_errors,
            error_rate,
            last_error_at,
            error_types,
        })
    }

    /// 生成单个 Provider 的诊断报告
    pub async fn diagnose_provider(
        &self,
        provider: &dyn ModelProvider,
        provider_name: &str,
        model: &str,
        health_record: &ProviderHealthRecord,
    ) -> ProviderDiagnosticReport {
        let mut items = Vec::new();
        let mut score = 100u32;

        // 1. 健康状态检查
        let health_item = match health_record.state {
            ProviderHealthState::Healthy => DiagnosticItem {
                name: "健康状态".to_string(),
                level: DiagnosticLevel::Ok,
                message: "Provider 运行正常".to_string(),
                suggestion: None,
                metrics: None,
            },
            ProviderHealthState::Degraded => {
                score = score.saturating_sub(30);
                DiagnosticItem {
                    name: "健康状态".to_string(),
                    level: DiagnosticLevel::Warning,
                    message: format!(
                        "Provider 处于降级状态，连续失败 {} 次",
                        health_record.consecutive_failures
                    ),
                    suggestion: Some("建议检查网络连接和 API 密钥配置".to_string()),
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert(
                            "consecutive_failures".to_string(),
                            health_record.consecutive_failures as f64,
                        );
                        m.insert(
                            "consecutive_successes".to_string(),
                            health_record.consecutive_successes as f64,
                        );
                        m
                    }),
                }
            }
            ProviderHealthState::Dead => {
                score = score.saturating_sub(60);
                DiagnosticItem {
                    name: "健康状态".to_string(),
                    level: DiagnosticLevel::Error,
                    message: format!(
                        "Provider 不可用，处于冷却期直到 {} (Unix {}s)",
                        chrono::DateTime::from_timestamp(
                            health_record.cooldown_until_unix as i64,
                            0
                        )
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_else(|| "未知".to_string()),
                        health_record.cooldown_until_unix
                    ),
                    suggestion: Some("请等待冷却期结束或检查 Provider 配置".to_string()),
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert(
                            "cooldown_until".to_string(),
                            health_record.cooldown_until_unix as f64,
                        );
                        m.insert(
                            "total_failures".to_string(),
                            health_record.total_failures as f64,
                        );
                        m
                    }),
                }
            }
        };
        let is_healthy = health_item.level == DiagnosticLevel::Ok;
        items.push(health_item);

        // 2. 连接测试（仅在健康状态下执行）
        let connection_test = if is_healthy {
            let result = self.test_connection(provider, provider_name, model).await;
            if result.success {
                items.push(DiagnosticItem {
                    name: "连接测试".to_string(),
                    level: DiagnosticLevel::Ok,
                    message: format!("连接成功，延迟 {}ms", result.latency_ms),
                    suggestion: None,
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert("latency_ms".to_string(), result.latency_ms as f64);
                        m
                    }),
                });
            } else {
                score = score.saturating_sub(20);
                items.push(DiagnosticItem {
                    name: "连接测试".to_string(),
                    level: DiagnosticLevel::Error,
                    message: format!(
                        "连接失败: {}",
                        result.error.as_deref().unwrap_or("未知错误")
                    ),
                    suggestion: Some("检查 API 密钥和网络连接".to_string()),
                    metrics: None,
                });
            }
            Some(result)
        } else {
            None
        };

        // 3. 延迟统计
        let latency_stats = self.compute_latency_stats(provider_name);
        if let Some(ref stats) = latency_stats {
            if stats.avg_ms > 5000.0 {
                score = score.saturating_sub(15);
                items.push(DiagnosticItem {
                    name: "延迟统计".to_string(),
                    level: DiagnosticLevel::Warning,
                    message: format!("平均延迟 {:.0}ms 较高", stats.avg_ms),
                    suggestion: Some("考虑切换到延迟更低的 Provider 或区域".to_string()),
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert("avg_ms".to_string(), stats.avg_ms);
                        m.insert("p95_ms".to_string(), stats.p95_ms as f64);
                        m.insert("p99_ms".to_string(), stats.p99_ms as f64);
                        m
                    }),
                });
            } else {
                items.push(DiagnosticItem {
                    name: "延迟统计".to_string(),
                    level: DiagnosticLevel::Ok,
                    message: format!("平均延迟 {:.0}ms，P95 {}ms", stats.avg_ms, stats.p95_ms),
                    suggestion: None,
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert("avg_ms".to_string(), stats.avg_ms);
                        m.insert("p95_ms".to_string(), stats.p95_ms as f64);
                        m
                    }),
                });
            }
        }

        // 4. 错误统计
        let error_stats = self.compute_error_stats(provider_name);
        if let Some(ref stats) = error_stats {
            if stats.error_rate > 10.0 {
                score = score.saturating_sub(25);
                items.push(DiagnosticItem {
                    name: "错误统计".to_string(),
                    level: DiagnosticLevel::Error,
                    message: format!("错误率 {:.1}% 过高", stats.error_rate),
                    suggestion: Some("检查 Provider 配置和 API 限制".to_string()),
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert("error_rate".to_string(), stats.error_rate);
                        m.insert("total_errors".to_string(), stats.total_errors as f64);
                        m
                    }),
                });
            } else if stats.error_rate > 0.0 {
                items.push(DiagnosticItem {
                    name: "错误统计".to_string(),
                    level: DiagnosticLevel::Ok,
                    message: format!(
                        "错误率 {:.1}%，共 {} 次错误",
                        stats.error_rate, stats.total_errors
                    ),
                    suggestion: None,
                    metrics: Some({
                        let mut m = HashMap::new();
                        m.insert("error_rate".to_string(), stats.error_rate);
                        m
                    }),
                });
            }
        }

        // 5. 总体评分
        items.push(DiagnosticItem {
            name: "总体评分".to_string(),
            level: if score >= 80 {
                DiagnosticLevel::Ok
            } else if score >= 50 {
                DiagnosticLevel::Warning
            } else {
                DiagnosticLevel::Error
            },
            message: format!("评分: {}/100", score),
            suggestion: if score < 50 {
                Some("建议立即检查 Provider 配置".to_string())
            } else {
                None
            },
            metrics: Some({
                let mut m = HashMap::new();
                m.insert("score".to_string(), score as f64);
                m
            }),
        });

        ProviderDiagnosticReport {
            provider_name: provider_name.to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            overall_health: health_record.state,
            items,
            connection_test,
            latency_stats,
            error_stats,
            score,
        }
    }

    /// 生成综合诊断报告
    ///
    /// `models` 给出每个 provider 对应的模型名（键与 `providers` 一致）——
    /// 连接测试必须带真实模型名，否则服务端一律回 400。
    pub async fn diagnose_all(
        &self,
        providers: &HashMap<String, (&dyn ModelProvider, &ProviderHealthRecord)>,
        models: &HashMap<String, String>,
    ) -> ComprehensiveDiagnosticReport {
        let mut reports = Vec::new();
        let mut recommendations = Vec::new();
        let mut total_score = 0u32;

        for (name, (provider, health)) in providers {
            let model = models.get(name).map(|s| s.as_str()).unwrap_or("");
            let report = self.diagnose_provider(*provider, name, model, health).await;
            total_score += report.score;
            reports.push(report);
        }

        let overall_score = if reports.is_empty() {
            0
        } else {
            total_score / reports.len() as u32
        };

        // 汇总建议
        let mut has_error = false;
        let mut has_warning = false;
        for report in &reports {
            if report.overall_health == ProviderHealthState::Dead {
                has_error = true;
                recommendations.push(format!(
                    "{} 不可用，请检查配置并等待冷却期结束",
                    report.provider_name
                ));
            } else if report.overall_health == ProviderHealthState::Degraded {
                has_warning = true;
                recommendations.push(format!("{} 处于降级状态，建议监控", report.provider_name));
            }

            for item in &report.items {
                if item.level >= DiagnosticLevel::Error {
                    if let Some(ref suggestion) = item.suggestion {
                        recommendations.push(format!("[{}] {}", report.provider_name, suggestion));
                    }
                }
            }
        }

        if overall_score < 50 {
            recommendations.insert(
                0,
                "整体健康状况较差，建议立即检查所有 Provider 配置".to_string(),
            );
        }

        // v1.0.442：`has_error` / `has_warning` 此前赋值后**从未被读取**
        // （编译器一直在报 unused_assignments warning）。
        // 它们统计出来的信息不该浪费 —— 汇总成首条结论，让调用方一眼看到
        // 「全挂」还是「部分降级」，而不必自己再遍历一遍报告。
        let summary = match (has_error, has_warning) {
            (true, _) => format!(
                "共 {} 个 Provider，其中 {} 个不可用",
                reports.len(),
                reports
                    .iter()
                    .filter(|r| r.overall_health == ProviderHealthState::Dead)
                    .count()
            ),
            (false, true) => format!(
                "共 {} 个 Provider，无完全故障但存在降级项，建议关注延迟与错误率",
                reports.len()
            ),
            (false, false) => format!("共 {} 个 Provider，全部状态正常", reports.len()),
        };
        recommendations.insert(0, summary);

        ComprehensiveDiagnosticReport {
            timestamp: chrono::Utc::now().to_rfc3339(),
            providers: reports,
            overall_score,
            recommendations,
        }
    }

    /// 清空历史数据
    pub fn clear_history(&mut self) {
        self.latency_history.clear();
        self.error_history.clear();
    }
}

impl Default for ProviderDoctor {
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
    fn test_diagnostic_item() {
        let item = DiagnosticItem {
            name: "测试".to_string(),
            level: DiagnosticLevel::Ok,
            message: "一切正常".to_string(),
            suggestion: None,
            metrics: None,
        };
        assert_eq!(item.level, DiagnosticLevel::Ok);
        assert_eq!(item.name, "测试");
    }

    #[test]
    fn test_record_latency() {
        let mut doctor = ProviderDoctor::new();
        doctor.record_latency("test_provider", 100);
        doctor.record_latency("test_provider", 200);
        doctor.record_latency("test_provider", 300);

        let stats = doctor.compute_latency_stats("test_provider").unwrap();
        assert_eq!(stats.min_ms, 100);
        assert_eq!(stats.max_ms, 300);
        assert_eq!(stats.sample_count, 3);
    }

    #[test]
    fn test_record_error() {
        let mut doctor = ProviderDoctor::new();
        doctor.record_error("test_provider", "timeout");
        doctor.record_error("test_provider", "timeout");
        doctor.record_error("test_provider", "rate_limit");

        let stats = doctor.compute_error_stats("test_provider").unwrap();
        assert_eq!(stats.total_errors, 3);
        assert_eq!(stats.error_types.get("timeout"), Some(&2));
        assert_eq!(stats.error_types.get("rate_limit"), Some(&1));
    }

    #[test]
    fn test_empty_stats() {
        let doctor = ProviderDoctor::new();
        assert!(doctor.compute_latency_stats("nonexistent").is_none());
        assert!(doctor.compute_error_stats("nonexistent").is_none());
    }

    #[test]
    fn test_clear_history() {
        let mut doctor = ProviderDoctor::new();
        doctor.record_latency("test", 100);
        doctor.record_error("test", "error");
        doctor.clear_history();

        assert!(doctor.compute_latency_stats("test").is_none());
        assert!(doctor.compute_error_stats("test").is_none());
    }

    #[test]
    fn test_latency_stats_p95() {
        let mut doctor = ProviderDoctor::new();
        for i in 0..100 {
            doctor.record_latency("test", i as u64 * 10);
        }

        let stats = doctor.compute_latency_stats("test").unwrap();
        assert_eq!(stats.sample_count, 100);
        assert!(stats.p95_ms >= 940);
        assert!(stats.p99_ms >= 980);
    }

    #[test]
    fn test_latency_history_bound() {
        let mut doctor = ProviderDoctor::new();
        doctor.max_latency_samples = 10;
        for i in 0..20 {
            doctor.record_latency("test", i as u64);
        }

        let stats = doctor.compute_latency_stats("test").unwrap();
        assert_eq!(stats.sample_count, 10);
    }
}
