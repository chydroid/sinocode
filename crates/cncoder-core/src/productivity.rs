// =============================================================================
// CnCoder Core - 生产力统计
// =============================================================================
// 借鉴 jcode `jcode-productivity-core`：
// - 追踪开发者每日/每周生产力指标
// - 统计代码编写量、工具调用次数、会话时长
// - 生成生产力报告和趋势分析
// - 持久化统计数据
// =============================================================================

use chrono::Datelike;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tracing::{debug, info, warn};

/// 自动保存间隔（秒）
const AUTO_SAVE_INTERVAL_SECS: u64 = 300; // 5 分钟

// =============================================================================
// 生产力统计
// =============================================================================

/// 生产力统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductivityStats {
    /// 统计日期（YYYY-MM-DD）
    pub date: String,
    /// 活跃会话数
    pub active_sessions: u64,
    /// 总消息数（用户消息 + Agent 响应）
    pub total_messages: u64,
    /// 总 token 消耗
    pub total_tokens: u64,
    /// 输入 token 数
    pub input_tokens: u64,
    /// 输出 token 数
    pub output_tokens: u64,
    /// 工具调用次数
    pub tool_calls: u64,
    /// 文件操作次数（读+写+编辑）
    pub file_operations: u64,
    /// 代码行数变更（估计）
    pub lines_changed: u64,
    /// 代码审查次数
    pub code_reviews: u64,
    /// 测试执行次数
    pub tests_run: u64,
    /// 活动时长（分钟）
    pub active_minutes: u64,
    /// 会话平均时长（分钟）
    pub avg_session_minutes: f64,
    /// 最常用的工具（前 5 个）
    pub top_tools: Vec<(String, u64)>,
    /// 最常用的模型（前 5 个）
    pub top_models: Vec<(String, u64)>,
    /// 生产力得分（综合指标，0-100）
    pub productivity_score: f64,
}

impl Default for ProductivityStats {
    fn default() -> Self {
        Self {
            date: String::new(),
            active_sessions: 0,
            total_messages: 0,
            total_tokens: 0,
            input_tokens: 0,
            output_tokens: 0,
            tool_calls: 0,
            file_operations: 0,
            lines_changed: 0,
            code_reviews: 0,
            tests_run: 0,
            active_minutes: 0,
            avg_session_minutes: 0.0,
            top_tools: Vec::new(),
            top_models: Vec::new(),
            productivity_score: 0.0,
        }
    }
}

// =============================================================================
// 会话生产力追踪
// =============================================================================

/// 单个会话的生产力追踪
#[derive(Debug, Clone, Default)]
struct SessionProductivity {
    messages: u64,
    tokens_in: u64,
    tokens_out: u64,
    tool_calls: u64,
    file_ops: u64,
    lines_changed: u64,
    reviews: u64,
    tests: u64,
    start_time: Option<Instant>,
    last_activity: Option<Instant>,
    tools_used: HashMap<String, u64>,
    models_used: HashMap<String, u64>,
    status: SessionStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SessionStatus {
    #[default]
    Active,
    Completed,
}

// =============================================================================
// 生产力追踪器
// =============================================================================

/// 会话追踪器最大数量
///
/// R8-FIX-005: 防止 `session_trackers` HashMap 无界增长导致内存泄漏。
/// 超过上限时，清理最早结束的已完成会话。
const MAX_SESSION_TRACKERS: usize = 100;

/// 生产力追踪器
///
/// 全局单例，追踪所有会话的生产力数据。
pub struct ProductivityTracker {
    /// 每日统计
    daily_stats: HashMap<String, ProductivityStats>,
    /// 会话追踪
    session_trackers: HashMap<String, SessionProductivity>,
    /// 数据目录
    data_dir: PathBuf,
    /// 上次保存时间
    last_save: Instant,
    /// R8-FIX-005: 上次自动清理时间
    last_cleanup: Instant,
}

impl ProductivityTracker {
    /// 创建新的追踪器
    pub fn new(data_dir: PathBuf) -> Self {
        let mut tracker = Self {
            daily_stats: HashMap::new(),
            session_trackers: HashMap::new(),
            data_dir,
            last_save: Instant::now(),
            last_cleanup: Instant::now(),
        };
        if let Err(e) = tracker.load() {
            warn!("加载生产力统计数据失败（首次启动可忽略）: {}", e);
        }
        tracker
    }

    /// 获取今天的日期字符串（YYYY-MM-DD）
    fn today() -> String {
        chrono::Local::now().format("%Y-%m-%d").to_string()
    }

    /// 确保当天的统计条目存在
    fn ensure_today(&mut self) {
        let today = Self::today();
        self.daily_stats
            .entry(today)
            .or_insert_with(|| ProductivityStats {
                date: Self::today(),
                ..Default::default()
            });
    }

    /// 尝试自动保存（每 5 分钟）
    fn try_auto_save(&mut self) {
        if self.last_save.elapsed().as_secs() >= AUTO_SAVE_INTERVAL_SECS {
            if let Err(e) = self.save() {
                warn!("自动保存生产力统计数据失败: {}", e);
            }
            self.last_save = Instant::now();
        }
    }

    // =========================================================================
    // 会话追踪
    // =========================================================================

    /// 开始追踪会话
    pub fn start_session(&mut self, session_id: &str) {
        // R8-FIX-001: 每次新会话时自动触发清理，防止 session_trackers 无界增长
        self.try_auto_cleanup();
        let now = Instant::now();
        self.session_trackers
            .entry(session_id.to_string())
            .and_modify(|sp| {
                sp.status = SessionStatus::Active;
                sp.start_time = Some(now);
                sp.last_activity = Some(now);
            })
            .or_insert_with(|| SessionProductivity {
                start_time: Some(now),
                last_activity: Some(now),
                status: SessionStatus::Active,
                ..Default::default()
            });
        debug!("ProductivityTracker: 开始追踪会话 {}", session_id);
    }

    /// 记录消息
    pub fn record_message(&mut self, session_id: &str, tokens_in: u64, tokens_out: u64) {
        self.ensure_today();
        let today = Self::today();

        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        sp.messages += 1;
        sp.tokens_in += tokens_in;
        sp.tokens_out += tokens_out;
        sp.last_activity = Some(Instant::now());

        if sp.start_time.is_none() {
            sp.start_time = Some(Instant::now());
        }

        if let Some(stats) = self.daily_stats.get_mut(&today) {
            stats.total_messages += 1;
            stats.total_tokens += tokens_in + tokens_out;
            stats.input_tokens += tokens_in;
            stats.output_tokens += tokens_out;
        }

        self.try_auto_save();
    }

    /// 记录工具调用
    pub fn record_tool_call(&mut self, session_id: &str, tool_name: &str) {
        self.ensure_today();
        let today = Self::today();

        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        sp.tool_calls += 1;
        sp.last_activity = Some(Instant::now());
        *sp.tools_used.entry(tool_name.to_string()).or_insert(0) += 1;

        if let Some(stats) = self.daily_stats.get_mut(&today) {
            stats.tool_calls += 1;
        }

        self.try_auto_save();
    }

    /// 记录文件操作
    pub fn record_file_operation(&mut self, session_id: &str, lines: u64) {
        self.ensure_today();
        let today = Self::today();

        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        sp.file_ops += 1;
        sp.lines_changed += lines;
        sp.last_activity = Some(Instant::now());

        if let Some(stats) = self.daily_stats.get_mut(&today) {
            stats.file_operations += 1;
            stats.lines_changed += lines;
        }

        self.try_auto_save();
    }

    /// 记录代码审查
    pub fn record_code_review(&mut self, session_id: &str) {
        self.ensure_today();
        let today = Self::today();

        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        sp.reviews += 1;
        sp.last_activity = Some(Instant::now());

        if let Some(stats) = self.daily_stats.get_mut(&today) {
            stats.code_reviews += 1;
        }

        self.try_auto_save();
    }

    /// 记录测试执行
    pub fn record_test_run(&mut self, session_id: &str) {
        self.ensure_today();
        let today = Self::today();

        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        sp.tests += 1;
        sp.last_activity = Some(Instant::now());

        if let Some(stats) = self.daily_stats.get_mut(&today) {
            stats.tests_run += 1;
        }

        self.try_auto_save();
    }

    /// 记录模型使用
    pub fn record_model_used(&mut self, session_id: &str, model: &str) {
        let sp = self
            .session_trackers
            .entry(session_id.to_string())
            .or_default();

        *sp.models_used.entry(model.to_string()).or_insert(0) += 1;
        sp.last_activity = Some(Instant::now());
    }

    /// 结束会话追踪
    pub fn end_session(&mut self, session_id: &str) {
        self.ensure_today();
        let today = Self::today();

        if let Some(sp) = self.session_trackers.get_mut(session_id) {
            sp.status = SessionStatus::Completed;

            // 计算活动时长
            if let Some(start) = sp.start_time {
                let elapsed_secs = start.elapsed().as_secs();
                let minutes = (elapsed_secs as f64 / 60.0).ceil() as u64;

                if let Some(stats) = self.daily_stats.get_mut(&today) {
                    stats.active_minutes += minutes;
                    stats.active_sessions += 1;
                    stats.avg_session_minutes = if stats.active_sessions > 0 {
                        stats.active_minutes as f64 / stats.active_sessions as f64
                    } else {
                        0.0
                    };
                }
            }
        }

        // 汇总工具和模型使用
        self.aggregate_tools_and_models(&today);

        // 计算生产力得分
        self.recalculate_score(&today);

        // 保存
        if let Err(e) = self.save() {
            warn!("结束会话时保存生产力统计数据失败: {}", e);
        }

        debug!("ProductivityTracker: 结束追踪会话 {}", session_id);
    }

    /// 汇总工具和模型使用统计
    fn aggregate_tools_and_models(&mut self, date: &str) {
        let mut all_tools: HashMap<String, u64> = HashMap::new();
        let mut all_models: HashMap<String, u64> = HashMap::new();

        for sp in self.session_trackers.values() {
            for (tool, count) in &sp.tools_used {
                *all_tools.entry(tool.clone()).or_insert(0) += count;
            }
            for (model, count) in &sp.models_used {
                *all_models.entry(model.clone()).or_insert(0) += count;
            }
        }

        if let Some(stats) = self.daily_stats.get_mut(date) {
            // 排序取前 5 个工具
            let mut tools: Vec<(String, u64)> = all_tools.into_iter().collect();
            tools.sort_by_key(|b| std::cmp::Reverse(b.1));
            stats.top_tools = tools.into_iter().take(5).collect();

            // 排序取前 5 个模型
            let mut models: Vec<(String, u64)> = all_models.into_iter().collect();
            models.sort_by_key(|b| std::cmp::Reverse(b.1));
            stats.top_models = models.into_iter().take(5).collect();
        }
    }

    /// 重新计算指定日期的生产力得分
    fn recalculate_score(&mut self, date: &str) {
        if let Some(stats) = self.daily_stats.get_mut(date) {
            stats.productivity_score = Self::calculate_score(stats);
        }
    }

    // =========================================================================
    // 查询
    // =========================================================================

    /// 获取今日统计
    pub fn get_today_stats(&self) -> ProductivityStats {
        let today = Self::today();
        self.daily_stats
            .get(&today)
            .cloned()
            .unwrap_or_else(|| ProductivityStats {
                date: today,
                ..Default::default()
            })
    }

    /// 获取本周统计（周一到周日）
    pub fn get_weekly_stats(&self) -> Vec<ProductivityStats> {
        let today = chrono::Local::now().date_naive();
        // 计算本周一的日期
        let weekday = today.weekday().num_days_from_monday();
        let monday = today - chrono::Duration::days(weekday as i64);

        let mut result = Vec::new();
        for i in 0..7 {
            let date = monday + chrono::Duration::days(i);
            let date_str = date.format("%Y-%m-%d").to_string();
            if let Some(stats) = self.daily_stats.get(&date_str) {
                result.push(stats.clone());
            } else {
                result.push(ProductivityStats {
                    date: date_str,
                    ..Default::default()
                });
            }
        }
        result
    }

    /// 获取指定日期范围统计
    pub fn get_stats_range(&self, from: &str, to: &str) -> Vec<ProductivityStats> {
        let mut result: Vec<&ProductivityStats> = self
            .daily_stats
            .iter()
            .filter(|(date, _)| date.as_str() >= from && date.as_str() <= to)
            .map(|(_, stats)| stats)
            .collect();

        result.sort_by(|a, b| a.date.cmp(&b.date));
        result.into_iter().cloned().collect()
    }

    // =========================================================================
    // 生产力得分计算
    // =========================================================================

    /// 计算生产力得分
    ///
    /// 算法：
    /// - 基础分 = 50
    /// - 每 1000 token/分钟 +5 分（高效，上限 20 分）
    /// - 每 10 次工具调用 +3 分（活跃，上限 15 分）
    /// - 每次代码审查 +5 分（质量，上限 15 分）
    /// - 每次测试执行 +2 分（质量保证，上限 10 分）
    /// - 上限 100 分
    fn calculate_score(stats: &ProductivityStats) -> f64 {
        let mut score = 50.0;

        // 效率得分：token/分钟
        if stats.active_minutes > 0 {
            let tokens_per_min = stats.total_tokens as f64 / stats.active_minutes as f64;
            let efficiency_bonus = (tokens_per_min / 1000.0 * 5.0).min(20.0);
            score += efficiency_bonus;
        }

        // 活跃得分：工具调用
        let activity_bonus = ((stats.tool_calls / 10) * 3) as f64;
        score += activity_bonus.min(15.0);

        // 质量得分：代码审查
        let review_bonus = (stats.code_reviews * 5) as f64;
        score += review_bonus.min(15.0);

        // 质量保证得分：测试
        let test_bonus = (stats.tests_run * 2) as f64;
        score += test_bonus.min(10.0);

        score.min(100.0)
    }

    // =========================================================================
    // 持久化
    // =========================================================================

    /// 获取存储文件路径
    fn storage_path(&self) -> PathBuf {
        self.data_dir.join("productivity").join("daily_stats.json")
    }

    /// 保存统计数据到磁盘
    fn save(&self) -> Result<(), String> {
        let storage_path = self.storage_path();

        // 确保目录存在
        if let Some(parent) = storage_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 productivity 数据目录失败: {}", e))?;
            }
        }

        let json = serde_json::to_string_pretty(&self.daily_stats)
            .map_err(|e| format!("序列化生产力统计数据失败: {}", e))?;

        std::fs::write(&storage_path, json)
            .map_err(|e| format!("写入生产力统计数据失败: {}", e))?;

        debug!("ProductivityTracker: 统计数据已保存到 {:?}", storage_path);
        Ok(())
    }

    /// 从磁盘加载统计数据
    fn load(&mut self) -> Result<(), String> {
        let storage_path = self.storage_path();

        if !storage_path.exists() {
            debug!("ProductivityTracker: 数据文件不存在，从空白开始");
            return Ok(());
        }

        let json = std::fs::read_to_string(&storage_path)
            .map_err(|e| format!("读取生产力统计数据失败: {}", e))?;

        self.daily_stats = serde_json::from_str(&json)
            .map_err(|e| format!("反序列化生产力统计数据失败: {}", e))?;

        info!(
            "ProductivityTracker: 已加载 {} 天的统计数据",
            self.daily_stats.len()
        );
        Ok(())
    }

    /// 清理已结束的会话追踪器（防止内存泄漏）
    ///
    /// 保留最近 24 小时内结束的会话，清理更早的。
    /// R8-FIX-005: 同时限制最大会话追踪器数量，超过 MAX_SESSION_TRACKERS 时
    /// 强制清理最早结束的已完成会话。
    pub fn cleanup_completed_sessions(&mut self) {
        let cutoff = Instant::now().checked_sub(std::time::Duration::from_secs(86400));

        self.session_trackers.retain(|_, sp| {
            if sp.status != SessionStatus::Completed {
                return true;
            }
            // 仅保留最近 24 小时内结束的
            if let Some(cutoff) = cutoff {
                if let Some(last_activity) = sp.last_activity {
                    return last_activity > cutoff;
                }
            }
            true
        });

        // R8-FIX-005: 如果仍然超过上限，按 last_activity 排序，清理最早的已完成会话
        if self.session_trackers.len() > MAX_SESSION_TRACKERS {
            let mut completed: Vec<(String, Option<Instant>)> = self
                .session_trackers
                .iter()
                .filter(|(_, sp)| sp.status == SessionStatus::Completed)
                .map(|(id, sp)| (id.clone(), sp.last_activity))
                .collect();
            // 按 last_activity 升序（最早的在前面）
            completed.sort_by_key(|(_, t)| *t);
            let to_remove = self
                .session_trackers
                .len()
                .saturating_sub(MAX_SESSION_TRACKERS);
            for (id, _) in completed.iter().take(to_remove) {
                self.session_trackers.remove(id);
            }
            if to_remove > 0 {
                debug!(
                    "ProductivityTracker: 强制清理 {} 个超限会话追踪器（当前 {} 个）",
                    to_remove,
                    self.session_trackers.len()
                );
            }
        }

        debug!(
            "ProductivityTracker: 清理后剩余 {} 个会话追踪器",
            self.session_trackers.len()
        );
    }

    /// R8-FIX-001: 自动清理（每 30 分钟触发一次）
    ///
    /// 借鉴 jcode 的定期内存管理策略，在 `start_session` 和 `end_session`
    /// 时自动调用，防止 `session_trackers` 无界增长。
    fn try_auto_cleanup(&mut self) {
        const AUTO_CLEANUP_INTERVAL_SECS: u64 = 1800; // 30 分钟
        if self.last_cleanup.elapsed().as_secs() >= AUTO_CLEANUP_INTERVAL_SECS {
            self.cleanup_completed_sessions();
            self.last_cleanup = Instant::now();
        }
    }
}

// =============================================================================
// 全局单例
// =============================================================================

/// 全局生产力追踪器
static PRODUCTIVITY_TRACKER: OnceLock<Mutex<ProductivityTracker>> = OnceLock::new();

/// 获取全局生产力追踪器
pub fn global_productivity_tracker() -> &'static Mutex<ProductivityTracker> {
    PRODUCTIVITY_TRACKER.get_or_init(|| {
        let default_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".cncoder");
        Mutex::new(ProductivityTracker::new(default_dir))
    })
}

/// 初始化生产力追踪器
///
/// 应尽早调用（如 main 入口），设置数据目录。
pub fn init_productivity_tracker(data_dir: PathBuf) {
    let tracker = Mutex::new(ProductivityTracker::new(data_dir));
    // OnceLock::set 可能失败（如果已被初始化），忽略错误
    let _ = PRODUCTIVITY_TRACKER.set(tracker);
    info!("ProductivityTracker: 全局追踪器已初始化");
}

// =============================================================================
// 生产力报告
// =============================================================================

/// 生产力报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductivityReport {
    /// 报告标题
    pub title: String,
    /// 报告日期范围
    pub date_range: (String, String),
    /// 每日统计
    pub daily_stats: Vec<ProductivityStats>,
    /// 总计
    pub total: ProductivityStats,
    /// 趋势分析
    pub trends: Vec<Trend>,
    /// 建议
    pub suggestions: Vec<String>,
}

/// 趋势
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trend {
    pub metric: String,
    pub direction: TrendDirection,
    pub change_percent: f64,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TrendDirection {
    Up,
    Down,
    Stable,
}

/// 生成生产力报告
pub fn generate_report(tracker: &ProductivityTracker, from: &str, to: &str) -> ProductivityReport {
    let daily_stats = tracker.get_stats_range(from, to);

    // 汇总总计
    let mut total = ProductivityStats {
        date: format!("{} ~ {}", from, to),
        ..Default::default()
    };

    let mut total_sessions = 0u64;
    let mut total_minutes = 0u64;

    for stats in &daily_stats {
        total.total_messages += stats.total_messages;
        total.total_tokens += stats.total_tokens;
        total.input_tokens += stats.input_tokens;
        total.output_tokens += stats.output_tokens;
        total.tool_calls += stats.tool_calls;
        total.file_operations += stats.file_operations;
        total.lines_changed += stats.lines_changed;
        total.code_reviews += stats.code_reviews;
        total.tests_run += stats.tests_run;
        total_sessions += stats.active_sessions;
        total_minutes += stats.active_minutes;
    }

    total.active_sessions = total_sessions;
    total.active_minutes = total_minutes;
    total.avg_session_minutes = if total_sessions > 0 {
        total_minutes as f64 / total_sessions as f64
    } else {
        0.0
    };

    // 汇总工具和模型
    let mut all_tools: HashMap<String, u64> = HashMap::new();
    let mut all_models: HashMap<String, u64> = HashMap::new();
    for stats in &daily_stats {
        for (tool, count) in &stats.top_tools {
            *all_tools.entry(tool.clone()).or_insert(0) += count;
        }
        for (model, count) in &stats.top_models {
            *all_models.entry(model.clone()).or_insert(0) += count;
        }
    }
    let mut tools: Vec<(String, u64)> = all_tools.into_iter().collect();
    tools.sort_by_key(|b| std::cmp::Reverse(b.1));
    total.top_tools = tools.into_iter().take(5).collect();

    let mut models: Vec<(String, u64)> = all_models.into_iter().collect();
    models.sort_by_key(|b| std::cmp::Reverse(b.1));
    total.top_models = models.into_iter().take(5).collect();

    total.productivity_score = ProductivityTracker::calculate_score(&total);

    // 趋势分析
    let trends = analyze_trends(&daily_stats);

    // 建议
    let suggestions = generate_suggestions(&total, &trends);

    ProductivityReport {
        title: format!("生产力报告: {} ~ {}", from, to),
        date_range: (from.to_string(), to.to_string()),
        daily_stats,
        total,
        trends,
        suggestions,
    }
}

/// 分析趋势
fn analyze_trends(daily_stats: &[ProductivityStats]) -> Vec<Trend> {
    let mut trends = Vec::new();

    if daily_stats.len() < 2 {
        return trends;
    }

    let first = &daily_stats[0];
    let last = &daily_stats[daily_stats.len() - 1];

    #[allow(clippy::type_complexity)]
    let metrics: Vec<(&str, Box<dyn Fn(&ProductivityStats) -> f64>)> = vec![
        (
            "总消息数",
            Box::new(|s: &ProductivityStats| s.total_messages as f64),
        ),
        (
            "总 Token 消耗",
            Box::new(|s: &ProductivityStats| s.total_tokens as f64),
        ),
        (
            "工具调用次数",
            Box::new(|s: &ProductivityStats| s.tool_calls as f64),
        ),
        (
            "文件操作次数",
            Box::new(|s: &ProductivityStats| s.file_operations as f64),
        ),
        (
            "代码行数变更",
            Box::new(|s: &ProductivityStats| s.lines_changed as f64),
        ),
        (
            "代码审查次数",
            Box::new(|s: &ProductivityStats| s.code_reviews as f64),
        ),
        (
            "测试执行次数",
            Box::new(|s: &ProductivityStats| s.tests_run as f64),
        ),
        (
            "活动时长",
            Box::new(|s: &ProductivityStats| s.active_minutes as f64),
        ),
        (
            "生产力得分",
            Box::new(|s: &ProductivityStats| s.productivity_score),
        ),
    ];

    for (metric_name, extractor) in &metrics {
        let first_val = extractor(first);
        let last_val = extractor(last);

        let (direction, change_percent, description) = if first_val == 0.0 && last_val == 0.0 {
            (
                TrendDirection::Stable,
                0.0,
                format!("{} 无变化（无数据）", metric_name),
            )
        } else if first_val == 0.0 {
            (
                TrendDirection::Up,
                100.0,
                format!("{} 从 0 增至 {:.0}（新数据）", metric_name, last_val),
            )
        } else {
            let change = (last_val - first_val) / first_val * 100.0;
            let dir = if change > 5.0 {
                TrendDirection::Up
            } else if change < -5.0 {
                TrendDirection::Down
            } else {
                TrendDirection::Stable
            };
            let desc = match dir {
                TrendDirection::Up => {
                    format!("{} 上升 {:.1}%", metric_name, change)
                }
                TrendDirection::Down => {
                    format!("{} 下降 {:.1}%", metric_name, -change)
                }
                TrendDirection::Stable => {
                    format!("{} 保持稳定", metric_name)
                }
            };
            (dir, change, desc)
        };

        trends.push(Trend {
            metric: metric_name.to_string(),
            direction,
            change_percent: change_percent.abs(),
            description,
        });
    }

    trends
}

/// 生成改进建议
fn generate_suggestions(total: &ProductivityStats, trends: &[Trend]) -> Vec<String> {
    let mut suggestions = Vec::new();

    // 低生产力得分建议
    if total.productivity_score < 30.0 {
        suggestions
            .push("生产力得分较低，建议增加工具使用频率，充分利用 AI 辅助能力。".to_string());
    }

    // 代码审查过少建议
    if total.code_reviews == 0 && total.active_sessions > 0 {
        suggestions.push("本期未进行代码审查，建议定期审查代码以提升代码质量。".to_string());
    }

    // 测试过少建议
    if total.tests_run == 0 && total.lines_changed > 100 {
        suggestions.push("代码变更较多但未执行测试，建议增加测试覆盖以保证代码质量。".to_string());
    }

    // 下降趋势建议
    for trend in trends {
        if trend.direction == TrendDirection::Down && trend.change_percent > 20.0 {
            match trend.metric.as_str() {
                "总消息数" => {
                    suggestions
                        .push("消息数大幅下降，检查是否减少了与 AI 助手的互动。".to_string());
                }
                "工具调用次数" => {
                    suggestions
                        .push("工具调用次数下降，建议更多利用自动化工具提升效率。".to_string());
                }
                "生产力得分" => {
                    suggestions
                        .push("生产力得分下降，建议回顾工作流程，找出效率瓶颈。".to_string());
                }
                _ => {}
            }
        }
    }

    // 上升趋势鼓励
    for trend in trends {
        if trend.direction == TrendDirection::Up && trend.change_percent > 30.0 {
            match trend.metric.as_str() {
                "生产力得分" => {
                    suggestions.push("生产力得分显著提升，继续保持！".to_string());
                }
                "工具调用次数" => {
                    suggestions
                        .push("工具调用次数增加，说明你正在充分利用 AI 辅助能力。".to_string());
                }
                _ => {}
            }
        }
    }

    if suggestions.is_empty() {
        suggestions.push("你的生产力表现稳定，继续保持当前的工作节奏。".to_string());
    }

    suggestions
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_tracker() -> ProductivityTracker {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        ProductivityTracker {
            daily_stats: HashMap::new(),
            session_trackers: HashMap::new(),
            data_dir,
            last_save: Instant::now(),
            last_cleanup: Instant::now(),
        }
    }

    #[test]
    fn test_productivity_stats_default() {
        let stats = ProductivityStats::default();
        assert_eq!(stats.date, "");
        assert_eq!(stats.active_sessions, 0);
        assert_eq!(stats.total_messages, 0);
        assert_eq!(stats.productivity_score, 0.0);
    }

    #[test]
    fn test_start_session() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        assert!(tracker.session_trackers.contains_key("test-session-1"));
        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.status, SessionStatus::Active);
        assert!(sp.start_time.is_some());
    }

    #[test]
    fn test_record_message() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.messages, 1);
        assert_eq!(sp.tokens_in, 100);
        assert_eq!(sp.tokens_out, 50);

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.total_messages, 1);
        assert_eq!(stats.total_tokens, 150);
        assert_eq!(stats.input_tokens, 100);
        assert_eq!(stats.output_tokens, 50);
    }

    #[test]
    fn test_record_tool_call() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_tool_call("test-session-1", "read_file");
        tracker.record_tool_call("test-session-1", "read_file");
        tracker.record_tool_call("test-session-1", "write_file");

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.tool_calls, 3);
        assert_eq!(sp.tools_used.get("read_file"), Some(&2));
        assert_eq!(sp.tools_used.get("write_file"), Some(&1));

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.tool_calls, 3);
    }

    #[test]
    fn test_record_file_operation() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_file_operation("test-session-1", 50);
        tracker.record_file_operation("test-session-1", 30);

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.file_ops, 2);
        assert_eq!(sp.lines_changed, 80);

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.file_operations, 2);
        assert_eq!(stats.lines_changed, 80);
    }

    #[test]
    fn test_record_code_review() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_code_review("test-session-1");
        tracker.record_code_review("test-session-1");

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.reviews, 2);

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.code_reviews, 2);
    }

    #[test]
    fn test_record_test_run() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_test_run("test-session-1");
        tracker.record_test_run("test-session-1");
        tracker.record_test_run("test-session-1");

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.tests, 3);

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.tests_run, 3);
    }

    #[test]
    fn test_record_model_used() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_model_used("test-session-1", "gpt-4");
        tracker.record_model_used("test-session-1", "gpt-4");
        tracker.record_model_used("test-session-1", "claude-3");

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.models_used.get("gpt-4"), Some(&2));
        assert_eq!(sp.models_used.get("claude-3"), Some(&1));
    }

    #[test]
    fn test_end_session() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);
        tracker.record_tool_call("test-session-1", "read_file");

        tracker.end_session("test-session-1");

        let sp = tracker.session_trackers.get("test-session-1").unwrap();
        assert_eq!(sp.status, SessionStatus::Completed);

        let today = ProductivityTracker::today();
        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.active_sessions, 1);
    }

    #[test]
    fn test_calculate_score() {
        let stats = ProductivityStats {
            active_minutes: 60,
            total_tokens: 60000, // 1000 tokens/min
            tool_calls: 30,      // 3 * 3 = 9
            code_reviews: 2,     // 2 * 5 = 10
            tests_run: 3,        // 3 * 2 = 6
            ..Default::default()
        };

        let score = ProductivityTracker::calculate_score(&stats);
        // 50 + 5 (1000 tokens/min) + 9 + 10 + 6 = 80
        assert!((score - 80.0).abs() < 0.01, "Expected ~80, got {}", score);
    }

    #[test]
    fn test_calculate_score_max() {
        let stats = ProductivityStats {
            active_minutes: 60,
            total_tokens: 600000, // 10000 tokens/min → capped at 20
            tool_calls: 100,      // 10 * 3 = 30 → capped at 15
            code_reviews: 10,     // 10 * 5 = 50 → capped at 15
            tests_run: 10,        // 10 * 2 = 20 → capped at 10
            ..Default::default()
        };

        let score = ProductivityTracker::calculate_score(&stats);
        // 50 + 20 + 15 + 15 + 10 = 110 → capped at 100
        assert!((score - 100.0).abs() < 0.01, "Expected 100, got {}", score);
    }

    #[test]
    fn test_get_today_stats() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);

        let stats = tracker.get_today_stats();
        let today = ProductivityTracker::today();
        assert_eq!(stats.date, today);
        assert_eq!(stats.total_messages, 1);
    }

    #[test]
    fn test_get_weekly_stats() {
        let mut tracker = create_test_tracker();
        // 添加今天的统计数据
        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);

        let weekly = tracker.get_weekly_stats();
        assert_eq!(weekly.len(), 7); // 7 天

        let today = ProductivityTracker::today();
        let today_stats = weekly.iter().find(|s| s.date == today).unwrap();
        assert_eq!(today_stats.total_messages, 1);
    }

    #[test]
    fn test_get_stats_range() {
        let mut tracker = create_test_tracker();
        let today = ProductivityTracker::today();

        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);

        let range = tracker.get_stats_range(&today, &today);
        assert_eq!(range.len(), 1);
        assert_eq!(range[0].date, today);
        assert_eq!(range[0].total_messages, 1);
    }

    #[test]
    fn test_generate_report() {
        let mut tracker = create_test_tracker();
        let today = ProductivityTracker::today();

        tracker.start_session("test-session-1");
        tracker.record_message("test-session-1", 100, 50);
        tracker.record_tool_call("test-session-1", "read_file");
        tracker.record_file_operation("test-session-1", 10);
        tracker.record_code_review("test-session-1");
        tracker.record_test_run("test-session-1");
        tracker.end_session("test-session-1");

        let report = generate_report(&tracker, &today, &today);

        assert!(report.title.contains(&today));
        assert_eq!(report.date_range, (today.clone(), today));
        assert_eq!(report.daily_stats.len(), 1);
        assert_eq!(report.total.total_messages, 1);
        assert_eq!(report.total.total_tokens, 150);
        assert_eq!(report.total.tool_calls, 1);
        assert_eq!(report.total.file_operations, 1);
        assert_eq!(report.total.code_reviews, 1);
        assert_eq!(report.total.tests_run, 1);
        assert!(report.total.productivity_score > 0.0);
        assert!(!report.suggestions.is_empty());
    }

    #[test]
    fn test_aggregate_tools_and_models() {
        let mut tracker = create_test_tracker();
        let today = ProductivityTracker::today();

        tracker.start_session("test-session-1");
        tracker.record_tool_call("test-session-1", "read_file");
        tracker.record_tool_call("test-session-1", "read_file");
        tracker.record_tool_call("test-session-1", "write_file");
        tracker.record_model_used("test-session-1", "gpt-4");
        tracker.record_model_used("test-session-1", "gpt-4");
        tracker.record_model_used("test-session-1", "claude-3");

        tracker.aggregate_tools_and_models(&today);

        let stats = tracker.daily_stats.get(&today).unwrap();
        assert!(!stats.top_tools.is_empty());
        assert!(!stats.top_models.is_empty());

        // read_file 应该排第一
        assert_eq!(stats.top_tools[0].0, "read_file");
        assert_eq!(stats.top_tools[0].1, 2);
    }

    #[test]
    fn test_cleanup_completed_sessions() {
        let mut tracker = create_test_tracker();
        tracker.start_session("test-session-1");
        tracker.end_session("test-session-1");

        assert!(tracker.session_trackers.contains_key("test-session-1"));

        // 刚结束的会话不应被清理
        tracker.cleanup_completed_sessions();
        assert!(tracker.session_trackers.contains_key("test-session-1"));
    }

    #[test]
    fn test_multiple_sessions() {
        let mut tracker = create_test_tracker();
        let today = ProductivityTracker::today();

        tracker.start_session("session-1");
        tracker.record_message("session-1", 100, 50);
        tracker.record_tool_call("session-1", "read_file");

        tracker.start_session("session-2");
        tracker.record_message("session-2", 200, 100);
        tracker.record_tool_call("session-2", "write_file");

        tracker.end_session("session-1");
        tracker.end_session("session-2");

        let stats = tracker.daily_stats.get(&today).unwrap();
        assert_eq!(stats.total_messages, 2);
        assert_eq!(stats.total_tokens, 450);
        assert_eq!(stats.tool_calls, 2);
        assert_eq!(stats.active_sessions, 2);
    }

    #[test]
    fn test_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();

        {
            let mut tracker = ProductivityTracker::new(data_dir.clone());
            let _today = ProductivityTracker::today();
            tracker.start_session("test-session-1");
            tracker.record_message("test-session-1", 100, 50);
            tracker.record_tool_call("test-session-1", "read_file");
            tracker.end_session("test-session-1");

            tracker.save().unwrap();
        }

        // 重新加载
        {
            let tracker = ProductivityTracker::new(data_dir);
            let today = ProductivityTracker::today();
            let stats = tracker.daily_stats.get(&today);
            assert!(stats.is_some(), "应能加载已保存的统计数据");
            let stats = stats.unwrap();
            assert_eq!(stats.total_messages, 1);
            assert_eq!(stats.total_tokens, 150);
            assert_eq!(stats.tool_calls, 1);
        }
    }

    #[test]
    fn test_global_tracker() {
        // 初始化全局追踪器
        let dir = tempfile::tempdir().unwrap();
        init_productivity_tracker(dir.path().to_path_buf());

        let tracker = global_productivity_tracker();
        let mut tracker = tracker.lock().unwrap();

        tracker.start_session("global-test");
        tracker.record_message("global-test", 100, 50);

        let stats = tracker.get_today_stats();
        assert_eq!(stats.total_messages, 1);
        assert_eq!(stats.total_tokens, 150);
    }
}
