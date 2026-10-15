// =============================================================================
// SinoCode Core - 开发数据收集 (Development Data Collection)
// =============================================================================
// 借鉴 Continue.dev 的 Development Data 系统：
// - 自动追踪 AI 使用模式和影响
// - 记录交互类型、接受率、token 消耗等
// - 数据存储在本地 .sinocode/dev_data/ 目录
// - 支持导出和分析，帮助优化 AI 工作流
//
// 数据驱动改进：measure → analyze → optimize
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

// =============================================================================
// 交互记录
// =============================================================================

/// 交互类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum InteractionType {
    /// 代码生成
    CodeGeneration,
    /// 代码修复
    CodeFix,
    /// 代码审查
    CodeReview,
    /// 代码解释
    CodeExplain,
    /// 文档生成
    DocsGeneration,
    /// 测试生成
    TestGeneration,
    /// 重构
    Refactor,
    /// 安全检查
    SecurityCheck,
    /// 聊天问答
    Chat,
    /// 斜杠命令
    SlashCommand,
}

impl InteractionType {
    /// 从字符串解析
    ///
    /// 注：方法名借用 `FromStr` 语义但返回 `Option`，故未直接实现 `std::str::FromStr`。
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "code_generation" | "generation" | "generate" => Some(Self::CodeGeneration),
            "code_fix" | "fix" => Some(Self::CodeFix),
            "code_review" | "review" => Some(Self::CodeReview),
            "code_explain" | "explain" => Some(Self::CodeExplain),
            "docs" | "documentation" => Some(Self::DocsGeneration),
            "tests" | "test_generation" => Some(Self::TestGeneration),
            "refactor" => Some(Self::Refactor),
            "security" => Some(Self::SecurityCheck),
            "chat" => Some(Self::Chat),
            "slash_command" | "slash" => Some(Self::SlashCommand),
            _ => None,
        }
    }
}

/// 交互结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum InteractionOutcome {
    /// 用户接受了建议
    Accepted,
    /// 用户拒绝了建议
    Rejected,
    /// 用户部分接受（修改后采用）
    PartiallyAccepted,
    /// 建议被忽略（未响应）
    Ignored,
    /// 执行出错
    Error,
}

/// 单次交互记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractionRecord {
    /// 唯一 ID
    pub id: String,
    /// 时间戳
    pub timestamp: DateTime<Utc>,
    /// 交互类型
    pub interaction_type: InteractionType,
    /// 结果
    pub outcome: InteractionOutcome,
    /// 使用的模型
    pub model: String,
    /// 输入 token 数
    pub input_tokens: usize,
    /// 输出 token 数
    pub output_tokens: usize,
    /// 响应时间（毫秒）
    pub duration_ms: u64,
    /// 涉及的文件路径
    pub files: Vec<String>,
    /// 斜杠命令名（如果适用）
    pub slash_command: Option<String>,
    /// 会话 ID
    pub session_id: Option<String>,
}

impl InteractionRecord {
    /// 创建新记录
    pub fn new(
        interaction_type: InteractionType,
        outcome: InteractionOutcome,
        model: &str,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            interaction_type,
            outcome,
            model: model.to_string(),
            input_tokens: 0,
            output_tokens: 0,
            duration_ms: 0,
            files: Vec::new(),
            slash_command: None,
            session_id: None,
        }
    }

    /// 设置 token 使用量
    pub fn with_tokens(mut self, input: usize, output: usize) -> Self {
        self.input_tokens = input;
        self.output_tokens = output;
        self
    }

    /// 设置响应时间
    pub fn with_duration(mut self, ms: u64) -> Self {
        self.duration_ms = ms;
        self
    }

    /// 设置涉及文件
    pub fn with_files(mut self, files: Vec<String>) -> Self {
        self.files = files;
        self
    }

    /// 总 token 数
    pub fn total_tokens(&self) -> usize {
        self.input_tokens + self.output_tokens
    }
}

// =============================================================================
// 统计汇总
// =============================================================================

/// 时间范围
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TimeRange {
    /// 今天
    Today,
    /// 最近 7 天
    Last7Days,
    /// 最近 30 天
    Last30Days,
    /// 全部
    All,
}

/// 统计汇总
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevDataStats {
    /// 总交互数
    pub total_interactions: usize,
    /// 接受数
    pub accepted: usize,
    /// 拒绝数
    pub rejected: usize,
    /// 部分接受数
    pub partially_accepted: usize,
    /// 错误数
    pub errors: usize,
    /// 接受率（0-100）
    pub acceptance_rate: f64,
    /// 总输入 token
    pub total_input_tokens: usize,
    /// 总输出 token
    pub total_output_tokens: usize,
    /// 总 token
    pub total_tokens: usize,
    /// 平均响应时间（毫秒）
    pub avg_duration_ms: f64,
    /// 按交互类型统计
    pub by_type: HashMap<String, usize>,
    /// 按模型统计
    pub by_model: HashMap<String, usize>,
    /// 时间范围
    pub time_range: TimeRange,
}

impl Default for DevDataStats {
    fn default() -> Self {
        Self {
            total_interactions: 0,
            accepted: 0,
            rejected: 0,
            partially_accepted: 0,
            errors: 0,
            acceptance_rate: 0.0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_tokens: 0,
            avg_duration_ms: 0.0,
            by_type: HashMap::new(),
            by_model: HashMap::new(),
            time_range: TimeRange::All,
        }
    }
}

impl DevDataStats {
    /// 从交互记录列表计算统计
    pub fn from_records(records: &[InteractionRecord], range: TimeRange) -> Self {
        let now = Utc::now();
        let cutoff = match &range {
            TimeRange::Today => now - chrono::Duration::hours(24),
            TimeRange::Last7Days => now - chrono::Duration::days(7),
            TimeRange::Last30Days => now - chrono::Duration::days(30),
            TimeRange::All => now - chrono::Duration::days(36500),
        };

        let filtered: Vec<&InteractionRecord> =
            records.iter().filter(|r| r.timestamp >= cutoff).collect();

        let total = filtered.len();
        if total == 0 {
            return Self {
                time_range: range,
                ..Default::default()
            };
        }

        let accepted = filtered
            .iter()
            .filter(|r| r.outcome == InteractionOutcome::Accepted)
            .count();
        let rejected = filtered
            .iter()
            .filter(|r| r.outcome == InteractionOutcome::Rejected)
            .count();
        let partially = filtered
            .iter()
            .filter(|r| r.outcome == InteractionOutcome::PartiallyAccepted)
            .count();
        let errors = filtered
            .iter()
            .filter(|r| r.outcome == InteractionOutcome::Error)
            .count();

        let acceptance_rate = if total > 0 {
            (accepted as f64 / total as f64) * 100.0
        } else {
            0.0
        };

        let total_input: usize = filtered.iter().map(|r| r.input_tokens).sum();
        let total_output: usize = filtered.iter().map(|r| r.output_tokens).sum();
        let avg_duration = if total > 0 {
            filtered.iter().map(|r| r.duration_ms as f64).sum::<f64>() / total as f64
        } else {
            0.0
        };

        let mut by_type = HashMap::new();
        let mut by_model = HashMap::new();
        for r in &filtered {
            let type_key = format!("{:?}", r.interaction_type).to_lowercase();
            *by_type.entry(type_key).or_insert(0) += 1;
            *by_model.entry(r.model.clone()).or_insert(0) += 1;
        }

        Self {
            total_interactions: total,
            accepted,
            rejected,
            partially_accepted: partially,
            errors,
            acceptance_rate,
            total_input_tokens: total_input,
            total_output_tokens: total_output,
            total_tokens: total_input + total_output,
            avg_duration_ms: avg_duration,
            by_type,
            by_model,
            time_range: range,
        }
    }

    /// 格式化为可读报告
    pub fn format_report(&self) -> String {
        let mut report = String::new();
        report.push_str("=== SinoCode 开发数据报告 ===\n\n");
        report.push_str(&format!("时间范围: {:?}\n", self.time_range));
        report.push_str(&format!("总交互次数: {}\n", self.total_interactions));
        report.push_str(&format!(
            "接受: {} ({:.1}%)\n",
            self.accepted, self.acceptance_rate
        ));
        report.push_str(&format!("拒绝: {}\n", self.rejected));
        report.push_str(&format!("部分接受: {}\n", self.partially_accepted));
        report.push_str(&format!("错误: {}\n\n", self.errors));
        report.push_str(&format!(
            "总 Token 使用: {} (输入: {}, 输出: {})\n",
            self.total_tokens, self.total_input_tokens, self.total_output_tokens
        ));
        report.push_str(&format!("平均响应时间: {:.0}ms\n\n", self.avg_duration_ms));

        if !self.by_type.is_empty() {
            report.push_str("按交互类型:\n");
            let mut types: Vec<_> = self.by_type.iter().collect();
            types.sort_by(|a, b| b.1.cmp(a.1));
            for (t, count) in types {
                report.push_str(&format!("  {}: {} 次\n", t, count));
            }
        }

        if !self.by_model.is_empty() {
            report.push_str("\n按模型:\n");
            let mut models: Vec<_> = self.by_model.iter().collect();
            models.sort_by(|a, b| b.1.cmp(a.1));
            for (m, count) in models {
                report.push_str(&format!("  {}: {} 次\n", m, count));
            }
        }

        report
    }
}

// =============================================================================
// 开发数据收集器
// =============================================================================

/// 开发数据收集器
///
/// 借鉴 Continue.dev 的 Development Data Collection：
/// - 在内存中累积交互记录
/// - 可选持久化到本地文件
/// - 线程安全（使用 Mutex）
pub struct DevDataCollector {
    /// 交互记录
    records: Mutex<Vec<InteractionRecord>>,
    /// 存储目录
    storage_dir: Option<PathBuf>,
}

impl DevDataCollector {
    /// 创建新收集器（仅内存）
    pub fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            storage_dir: None,
        }
    }

    /// 创建带持久化的收集器
    pub fn with_storage(storage_dir: PathBuf) -> Self {
        let collector = Self {
            records: Mutex::new(Vec::new()),
            storage_dir: Some(storage_dir.clone()),
        };
        collector.load_from_disk();
        collector
    }

    /// 使用默认路径创建
    ///
    /// 存储路径: `~/.sinocode/dev_data/`
    pub fn with_default_storage() -> Self {
        let storage_dir = dirs::home_dir()
            .map(|h| h.join(".sinocode").join("dev_data"))
            .unwrap_or_else(|| PathBuf::from(".sinocode/dev_data"));
        Self::with_storage(storage_dir)
    }

    /// 记录一次交互
    pub fn record(&self, record: InteractionRecord) {
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        records.push(record);
        // 内存上限保护：超过 10000 条时裁剪保留最近 5000 条
        if records.len() > 10000 {
            records.drain(0..5000);
        }
        // 超过 1000 条时自动持久化
        #[allow(clippy::manual_is_multiple_of)]
        if records.len() % 1000 == 0 {
            drop(records);
            self.save_to_disk();
        }
    }

    /// 获取所有记录
    pub fn get_records(&self) -> Vec<InteractionRecord> {
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 获取记录数量
    pub fn record_count(&self) -> usize {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 计算统计
    pub fn stats(&self, range: TimeRange) -> DevDataStats {
        let records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        DevDataStats::from_records(&records, range)
    }

    /// 清空记录
    pub fn clear(&self) {
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 持久化到磁盘
    pub fn save_to_disk(&self) {
        let storage_dir = match &self.storage_dir {
            Some(d) => d,
            None => return,
        };

        let records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if records.is_empty() {
            return;
        }

        // 确保目录存在
        // R16-DEEP-045: 不再静默丢弃目录创建失败，记录日志便于排查
        if let Err(e) = std::fs::create_dir_all(storage_dir) {
            tracing::warn!(
                "创建交互记录存储目录失败: {} : {}",
                storage_dir.display(),
                e
            );
            return;
        }

        // 按日期分文件存储
        let now = Utc::now();
        let date_str = now.format("%Y-%m-%d").to_string();
        let file_path = storage_dir.join(format!("interactions_{}.jsonl", date_str));

        // 覆盖模式写入 JSONL：每次保存重写整个当日文件
        // （原实现使用 append 模式但写入全部 records，导致旧记录被重复写入）
        use std::io::Write;
        match std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&file_path)
        {
            Ok(mut file) => {
                for record in records.iter() {
                    if let Ok(json) = serde_json::to_string(record) {
                        if let Err(e) = writeln!(file, "{}", json) {
                            tracing::warn!("写入交互记录失败: {}", e);
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!("打开交互记录文件失败: {} : {}", file_path.display(), e);
            }
        }
    }

    /// 从磁盘加载
    fn load_from_disk(&self) {
        let storage_dir = match &self.storage_dir {
            Some(d) => d.clone(),
            None => return,
        };

        if !storage_dir.exists() {
            return;
        }

        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());

        // 读取所有 .jsonl 文件
        if let Ok(entries) = std::fs::read_dir(&storage_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        for line in content.lines() {
                            if let Ok(record) = serde_json::from_str::<InteractionRecord>(line) {
                                records.push(record);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 导出为 JSON
    pub fn export_json(&self) -> Result<String, serde_json::Error> {
        let records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::to_string_pretty(&*records)
    }

    /// 导出统计报告
    pub fn export_report(&self, range: TimeRange) -> String {
        self.stats(range).format_report()
    }
}

impl Default for DevDataCollector {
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
    fn test_interaction_type_from_str() {
        assert_eq!(
            InteractionType::from_str("fix"),
            Some(InteractionType::CodeFix)
        );
        assert_eq!(
            InteractionType::from_str("review"),
            Some(InteractionType::CodeReview)
        );
        assert_eq!(
            InteractionType::from_str("tests"),
            Some(InteractionType::TestGeneration)
        );
        assert_eq!(InteractionType::from_str("unknown"), None);
    }

    #[test]
    fn test_interaction_record_creation() {
        let record = InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Accepted,
            "gpt-4",
        )
        .with_tokens(100, 200)
        .with_duration(1500);

        assert_eq!(record.interaction_type, InteractionType::CodeFix);
        assert_eq!(record.outcome, InteractionOutcome::Accepted);
        assert_eq!(record.model, "gpt-4");
        assert_eq!(record.input_tokens, 100);
        assert_eq!(record.output_tokens, 200);
        assert_eq!(record.total_tokens(), 300);
        assert_eq!(record.duration_ms, 1500);
    }

    #[test]
    fn test_dev_data_collector_record() {
        let collector = DevDataCollector::new();
        assert_eq!(collector.record_count(), 0);

        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "claude-3",
        ));

        assert_eq!(collector.record_count(), 1);
    }

    #[test]
    fn test_dev_data_stats_empty() {
        let collector = DevDataCollector::new();
        let stats = collector.stats(TimeRange::All);
        assert_eq!(stats.total_interactions, 0);
        assert_eq!(stats.acceptance_rate, 0.0);
    }

    #[test]
    fn test_dev_data_stats_with_records() {
        let collector = DevDataCollector::new();

        // 添加 3 条接受、1 条拒绝、1 条错误
        for _ in 0..3 {
            collector.record(InteractionRecord::new(
                InteractionType::CodeGeneration,
                InteractionOutcome::Accepted,
                "gpt-4",
            ));
        }
        collector.record(InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Rejected,
            "gpt-4",
        ));
        collector.record(InteractionRecord::new(
            InteractionType::CodeReview,
            InteractionOutcome::Error,
            "claude-3",
        ));

        let stats = collector.stats(TimeRange::All);
        assert_eq!(stats.total_interactions, 5);
        assert_eq!(stats.accepted, 3);
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.errors, 1);
        assert!((stats.acceptance_rate - 60.0).abs() < 0.1);
    }

    #[test]
    fn test_dev_data_stats_by_type() {
        let collector = DevDataCollector::new();

        collector.record(InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));
        collector.record(InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "claude-3",
        ));

        let stats = collector.stats(TimeRange::All);
        assert_eq!(stats.by_type.len(), 2);
        assert!(stats.by_type.values().any(|&v| v == 2));
    }

    #[test]
    fn test_dev_data_stats_by_model() {
        let collector = DevDataCollector::new();

        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "claude-3",
        ));
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));

        let stats = collector.stats(TimeRange::All);
        assert_eq!(stats.by_model.get("gpt-4"), Some(&2));
        assert_eq!(stats.by_model.get("claude-3"), Some(&1));
    }

    #[test]
    fn test_dev_data_stats_tokens() {
        let collector = DevDataCollector::new();

        collector.record(
            InteractionRecord::new(InteractionType::Chat, InteractionOutcome::Accepted, "gpt-4")
                .with_tokens(100, 200),
        );
        collector.record(
            InteractionRecord::new(InteractionType::Chat, InteractionOutcome::Accepted, "gpt-4")
                .with_tokens(50, 150),
        );

        let stats = collector.stats(TimeRange::All);
        assert_eq!(stats.total_input_tokens, 150);
        assert_eq!(stats.total_output_tokens, 350);
        assert_eq!(stats.total_tokens, 500);
    }

    #[test]
    fn test_dev_data_stats_duration() {
        let collector = DevDataCollector::new();

        collector.record(
            InteractionRecord::new(InteractionType::Chat, InteractionOutcome::Accepted, "gpt-4")
                .with_duration(1000),
        );
        collector.record(
            InteractionRecord::new(InteractionType::Chat, InteractionOutcome::Accepted, "gpt-4")
                .with_duration(3000),
        );

        let stats = collector.stats(TimeRange::All);
        assert!((stats.avg_duration_ms - 2000.0).abs() < 0.1);
    }

    #[test]
    fn test_format_report() {
        let collector = DevDataCollector::new();
        collector.record(InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));

        let report = collector.export_report(TimeRange::All);
        assert!(report.contains("开发数据报告"));
        assert!(report.contains("总交互次数: 1"));
        assert!(report.contains("gpt-4"));
    }

    #[test]
    fn test_export_json() {
        let collector = DevDataCollector::new();
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));

        let json = collector.export_json().unwrap();
        assert!(json.contains("interaction_type"));
        assert!(json.contains("gpt-4"));
    }

    #[test]
    fn test_clear() {
        let collector = DevDataCollector::new();
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));
        assert_eq!(collector.record_count(), 1);

        collector.clear();
        assert_eq!(collector.record_count(), 0);
    }

    #[test]
    fn test_record_with_files() {
        let record = InteractionRecord::new(
            InteractionType::CodeFix,
            InteractionOutcome::Accepted,
            "gpt-4",
        )
        .with_files(vec!["src/main.rs".to_string(), "src/lib.rs".to_string()]);

        assert_eq!(record.files.len(), 2);
        assert!(record.files.contains(&"src/main.rs".to_string()));
    }

    #[test]
    fn test_time_range_today() {
        let collector = DevDataCollector::new();

        // 今天的记录应该被包含
        collector.record(InteractionRecord::new(
            InteractionType::Chat,
            InteractionOutcome::Accepted,
            "gpt-4",
        ));

        let stats = collector.stats(TimeRange::Today);
        assert_eq!(stats.total_interactions, 1);
    }

    #[test]
    fn test_outcome_variants() {
        let outcomes = [
            InteractionOutcome::Accepted,
            InteractionOutcome::Rejected,
            InteractionOutcome::PartiallyAccepted,
            InteractionOutcome::Ignored,
            InteractionOutcome::Error,
        ];
        assert_eq!(outcomes.len(), 5);
    }
}
