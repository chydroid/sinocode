// =============================================================================
// SinoCode Core - Agent 循环改进 (Agent Loop Improvements)
// =============================================================================
// 本模块提供的主流改进：
// 1. 反思（Reflection）：工具执行后评估结果，决定下一步
// 2. 规划（Planning）：任务分解和计划生成
// 3. 自我修正（Self-Correction）：工具失败时自动调整
// 4. 错误恢复（Error Recovery）：分级错误处理策略
// 5. 进度追踪（Progress Tracking）：任务进度可视化
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 改进策略已完整实现，但尚未接入 agent/ 的 Agent Loop 主循环
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 Reflection/Planning/Self-Correction 策略接入 agent/ 的
//      handle_event 和 process_tool_result 流程
//
// 解决的问题：
//   1. Agent 缺乏结构化反思能力，容易陷入循环
//   2. 工具失败时缺乏智能重试策略
//   3. 缺乏任务规划和进度追踪
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use tracing::info;

// =============================================================================
// 反思系统
// =============================================================================

/// 反思结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reflection {
    /// 是否成功
    pub success: bool,
    /// 反思摘要
    pub summary: String,
    /// 学到的东西
    pub lessons: Vec<String>,
    /// 下一步建议
    pub next_steps: Vec<String>,
    /// 是否需要调整策略
    pub needs_strategy_change: bool,
    /// 建议的新策略
    pub suggested_strategy: Option<String>,
    /// 信心等级（0.0-1.0）
    pub confidence: f64,
    /// 反思时间戳
    pub timestamp: String,
}

impl Reflection {
    /// 创建成功反思
    pub fn success(summary: impl Into<String>, next_steps: Vec<String>) -> Self {
        Self {
            success: true,
            summary: summary.into(),
            lessons: Vec::new(),
            next_steps,
            needs_strategy_change: false,
            suggested_strategy: None,
            confidence: 0.8,
            timestamp: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// 创建失败反思
    pub fn failure(
        summary: impl Into<String>,
        lessons: Vec<String>,
        suggested_strategy: Option<String>,
    ) -> Self {
        Self {
            success: false,
            summary: summary.into(),
            lessons,
            next_steps: Vec::new(),
            needs_strategy_change: true,
            suggested_strategy,
            confidence: 0.3,
            timestamp: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// 反思引擎
pub struct ReflectionEngine {
    /// 反思历史（最近 N 条）
    history: VecDeque<Reflection>,
    /// 最大历史记录数
    max_history: usize,
    /// 连续失败次数
    consecutive_failures: usize,
    /// 连续失败阈值（触发策略切换）
    failure_threshold: usize,
}

impl ReflectionEngine {
    /// 创建反思引擎
    pub fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(20),
            max_history: 20,
            consecutive_failures: 0,
            failure_threshold: 3,
        }
    }

    /// 记录反思
    pub fn record(&mut self, reflection: Reflection) {
        if reflection.success {
            self.consecutive_failures = 0;
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        }

        if self.history.len() >= self.max_history {
            self.history.pop_front();
        }
        self.history.push_back(reflection);
    }

    /// 是否需要切换策略
    pub fn should_change_strategy(&self) -> bool {
        self.consecutive_failures >= self.failure_threshold
    }

    /// 获取最近失败的模式
    pub fn recent_failure_patterns(&self) -> Vec<String> {
        self.history
            .iter()
            .rev()
            .take(self.failure_threshold)
            .filter(|r| !r.success)
            .flat_map(|r| r.lessons.clone())
            .collect()
    }

    /// 获取建议的策略
    pub fn suggested_strategies(&self) -> Vec<String> {
        self.history
            .iter()
            .rev()
            .take(3)
            .filter_map(|r| r.suggested_strategy.clone())
            .collect()
    }

    /// 获取当前信心等级
    pub fn current_confidence(&self) -> f64 {
        if self.history.is_empty() {
            return 0.5;
        }
        let recent: Vec<f64> = self
            .history
            .iter()
            .rev()
            .take(5)
            .map(|r| r.confidence)
            .collect();
        recent.iter().sum::<f64>() / recent.len() as f64
    }

    /// 生成反思提示词（注入到 Agent 的系统提示中）
    pub fn to_prompt_text(&self) -> String {
        if self.history.is_empty() {
            return String::new();
        }

        let mut text = String::from("<reflection>\n");
        text.push_str("基于最近执行结果，注意以下反思：\n\n");

        let recent: Vec<&Reflection> = self.history.iter().rev().take(3).collect();

        for (i, r) in recent.iter().enumerate() {
            text.push_str(&format!(
                "### 反思 {} ({})\n",
                i + 1,
                if r.success { "成功" } else { "失败" }
            ));
            text.push_str(&format!("- 摘要: {}\n", r.summary));

            if !r.lessons.is_empty() {
                text.push_str("- 经验教训:\n");
                for lesson in &r.lessons {
                    text.push_str(&format!("  - {}\n", lesson));
                }
            }

            if !r.next_steps.is_empty() {
                text.push_str("- 下一步:\n");
                for step in &r.next_steps {
                    text.push_str(&format!("  - {}\n", step));
                }
            }

            if r.needs_strategy_change {
                if let Some(ref strategy) = r.suggested_strategy {
                    text.push_str(&format!("- **建议调整策略**: {}\n", strategy));
                }
            }
            text.push('\n');
        }

        if self.should_change_strategy() {
            text.push_str("⚠️ **注意**: 连续多次失败，请换用其他方法或工具完成任务。\n");
        }

        text.push_str("</reflection>\n");
        text
    }

    /// 分析工具执行结果，生成反思
    pub fn analyze_tool_result(
        &self,
        tool_name: &str,
        success: bool,
        output: &str,
        attempt: usize,
        max_attempts: usize,
    ) -> Reflection {
        if success {
            Reflection::success(
                format!("工具 {} 执行成功 (第 {} 次尝试)", tool_name, attempt),
                vec!["继续执行下一步".to_string()],
            )
        } else {
            let lessons = if output.contains("not found") {
                vec!["目标文件/资源不存在，检查路径是否正确".to_string()]
            } else if output.contains("permission") {
                vec!["权限不足，检查是否需要提升权限".to_string()]
            } else if output.contains("timeout") {
                vec!["操作超时，考虑减少操作范围或增加超时时间".to_string()]
            } else {
                vec![format!("工具 {} 执行失败，需要调整方案", tool_name)]
            };

            let strategy = if attempt >= max_attempts {
                Some("已达到最大重试次数，请使用替代方法或工具".to_string())
            } else {
                Some(format!(
                    "重试工具 {} (第 {} 次)，可能需要调整参数",
                    tool_name,
                    attempt + 1
                ))
            };

            Reflection::failure(
                format!(
                    "工具 {} 执行失败: {}",
                    tool_name,
                    output.chars().take(100).collect::<String>()
                ),
                lessons,
                strategy,
            )
        }
    }
}

impl Default for ReflectionEngine {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 规划系统
// =============================================================================

/// 计划步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    /// 步骤编号
    pub index: usize,
    /// 步骤描述
    pub description: String,
    /// 使用的工具
    pub tools: Vec<String>,
    /// 预期结果
    pub expected_result: String,
    /// 依赖的步骤编号
    #[serde(default)]
    pub dependencies: Vec<usize>,
    /// 状态
    #[serde(default)]
    pub status: PlanStepStatus,
    /// 预估 Token 消耗
    #[serde(default)]
    pub estimated_tokens: u64,
    /// 实际耗时（毫秒）
    #[serde(default)]
    pub actual_duration_ms: u64,
}

/// 步骤状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum PlanStepStatus {
    /// 待执行
    #[default]
    Pending,
    /// 执行中
    InProgress,
    /// 已完成
    Completed,
    /// 失败
    Failed,
    /// 已跳过
    Skipped,
}

/// 执行计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    /// 计划 ID
    pub id: String,
    /// 计划目标
    pub goal: String,
    /// 步骤列表
    pub steps: Vec<PlanStep>,
    /// 创建时间
    pub created_at: String,
    /// 状态
    pub status: PlanStatus,
    /// 总步骤数
    pub total_steps: usize,
    /// 已完成步骤数
    pub completed_steps: usize,
    /// 失败步骤数
    pub failed_steps: usize,
}

/// 计划状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Creating,
    Executing,
    Completed,
    Failed,
    Aborted,
}

/// 规划引擎
pub struct PlanningEngine {
    /// 当前计划
    current_plan: Option<Plan>,
    /// 计划历史
    history: VecDeque<Plan>,
    /// 最大历史记录数
    max_history: usize,
}

impl PlanningEngine {
    /// 创建规划引擎
    pub fn new() -> Self {
        Self {
            current_plan: None,
            history: VecDeque::with_capacity(10),
            max_history: 10,
        }
    }

    /// 创建新计划
    pub fn create_plan(&mut self, goal: &str, steps: Vec<PlanStep>) -> Plan {
        let plan = Plan {
            id: format!("plan_{}", chrono::Utc::now().timestamp_millis()),
            goal: goal.to_string(),
            total_steps: steps.len(),
            completed_steps: 0,
            failed_steps: 0,
            steps,
            created_at: chrono::Utc::now().to_rfc3339(),
            status: PlanStatus::Creating,
        };
        self.current_plan = Some(plan.clone());
        plan
    }

    /// 从文本描述解析计划（简单版）
    pub fn parse_plan_from_text(&mut self, goal: &str, text: &str) -> Plan {
        let steps: Vec<PlanStep> = text
            .lines()
            .filter(|l| {
                let trimmed = l.trim();
                trimmed.starts_with(|c: char| c.is_ascii_digit())
                    && (trimmed.contains('.') || trimmed.contains(')') || trimmed.contains('）'))
            })
            .enumerate()
            .map(|(i, line)| {
                let desc = line
                    .trim()
                    .trim_start_matches(|c: char| {
                        c.is_ascii_digit() || c == '.' || c == ')' || c == '）' || c == ' '
                    })
                    .to_string();
                PlanStep {
                    index: i,
                    description: desc,
                    tools: Vec::new(),
                    expected_result: String::new(),
                    dependencies: Vec::new(),
                    status: PlanStepStatus::Pending,
                    estimated_tokens: 0,
                    actual_duration_ms: 0,
                }
            })
            .collect();

        self.create_plan(goal, steps)
    }

    /// 标记步骤开始
    pub fn start_step(&mut self, step_index: usize) {
        if let Some(ref mut plan) = self.current_plan {
            if let Some(step) = plan.steps.get_mut(step_index) {
                step.status = PlanStepStatus::InProgress;
            }
            plan.status = PlanStatus::Executing;
        }
    }

    /// 标记步骤完成
    pub fn complete_step(&mut self, step_index: usize, duration_ms: u64) {
        if let Some(ref mut plan) = self.current_plan {
            if let Some(step) = plan.steps.get_mut(step_index) {
                step.status = PlanStepStatus::Completed;
                step.actual_duration_ms = duration_ms;
                plan.completed_steps = plan.completed_steps.saturating_add(1);
            }
            if plan.completed_steps >= plan.total_steps {
                plan.status = PlanStatus::Completed;
            }
        }
    }

    /// 标记步骤失败
    pub fn fail_step(&mut self, step_index: usize) {
        if let Some(ref mut plan) = self.current_plan {
            if let Some(step) = plan.steps.get_mut(step_index) {
                step.status = PlanStepStatus::Failed;
                plan.failed_steps = plan.failed_steps.saturating_add(1);
            }
        }
    }

    /// 跳过步骤
    pub fn skip_step(&mut self, step_index: usize) {
        if let Some(ref mut plan) = self.current_plan {
            if let Some(step) = plan.steps.get_mut(step_index) {
                step.status = PlanStepStatus::Skipped;
            }
        }
    }

    /// 获取下一个待执行的步骤
    pub fn next_pending_step(&self) -> Option<&PlanStep> {
        self.current_plan.as_ref().and_then(|plan| {
            plan.steps
                .iter()
                .find(|s| s.status == PlanStepStatus::Pending)
        })
    }

    /// 获取下一个待执行步骤的索引
    pub fn next_pending_step_index(&self) -> Option<usize> {
        self.current_plan.as_ref().and_then(|plan| {
            plan.steps
                .iter()
                .position(|s| s.status == PlanStepStatus::Pending)
        })
    }

    /// 获取进度
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.current_plan
            .as_ref()
            .map(|plan| (plan.completed_steps, plan.total_steps))
    }

    /// 获取进度百分比
    pub fn progress_percent(&self) -> Option<f64> {
        self.current_plan.as_ref().map(|plan| {
            if plan.total_steps == 0 {
                100.0
            } else {
                (plan.completed_steps as f64 / plan.total_steps as f64) * 100.0
            }
        })
    }

    /// 完成当前计划
    pub fn finish_plan(&mut self) {
        if let Some(plan) = self.current_plan.take() {
            if self.history.len() >= self.max_history {
                self.history.pop_front();
            }
            self.history.push_back(plan);
        }
    }

    /// 中止当前计划
    pub fn abort_plan(&mut self) {
        if let Some(mut plan) = self.current_plan.take() {
            plan.status = PlanStatus::Aborted;
            if self.history.len() >= self.max_history {
                self.history.pop_front();
            }
            self.history.push_back(plan);
        }
    }

    /// 生成计划提示词（注入到系统提示中）
    pub fn to_prompt_text(&self) -> String {
        if let Some(ref plan) = self.current_plan {
            let mut text = String::from("<plan>\n");
            text.push_str(&format!("## 当前计划: {}\n", plan.goal));
            text.push_str(&format!(
                "进度: {}/{} 步骤 ({:.0}%)\n\n",
                plan.completed_steps,
                plan.total_steps,
                self.progress_percent().unwrap_or(0.0)
            ));

            for step in &plan.steps {
                let status_icon = match step.status {
                    PlanStepStatus::Pending => "⬜",
                    PlanStepStatus::InProgress => "🔄",
                    PlanStepStatus::Completed => "✅",
                    PlanStepStatus::Failed => "❌",
                    PlanStepStatus::Skipped => "⏭️",
                };
                text.push_str(&format!(
                    "{} {}. {}\n",
                    status_icon,
                    step.index + 1,
                    step.description
                ));
            }

            text.push_str("\n请按计划步骤执行，每完成一步后继续下一步。\n");
            text.push_str("</plan>\n");
            text
        } else {
            String::new()
        }
    }

    /// 是否还有待执行的步骤
    pub fn has_pending_steps(&self) -> bool {
        self.current_plan
            .as_ref()
            .map(|p| p.steps.iter().any(|s| s.status == PlanStepStatus::Pending))
            .unwrap_or(false)
    }
}

impl Default for PlanningEngine {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 错误恢复策略
// =============================================================================

/// 错误分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCategory {
    /// 可重试错误（网络超时、临时故障）
    Retryable,
    /// 需要调整参数的错误
    ParameterError,
    /// 需要更换工具的错误
    ToolError,
    /// 需要用户介入的错误
    NeedsUserInput,
    /// 致命错误（无法恢复）
    Fatal,
}

/// 错误恢复策略
#[derive(Debug, Clone)]
pub struct ErrorRecovery {
    /// 错误分类
    pub category: ErrorCategory,
    /// 建议的操作
    pub suggested_action: String,
    /// 是否应该重试
    pub should_retry: bool,
    /// 最大重试次数
    pub max_retries: usize,
    /// 重试前等待时间（毫秒）
    pub retry_delay_ms: u64,
    /// 替代方案
    pub alternatives: Vec<String>,
}

/// 错误恢复引擎
pub struct ErrorRecoveryEngine {
    /// 每个工具的错误计数
    error_counts: std::collections::HashMap<String, usize>,
    /// 最大连续错误数
    max_errors: usize,
}

impl ErrorRecoveryEngine {
    /// 创建错误恢复引擎
    pub fn new() -> Self {
        Self {
            error_counts: std::collections::HashMap::new(),
            max_errors: 5,
        }
    }

    /// 分类错误
    pub fn categorize_error(&self, _tool_name: &str, error_message: &str) -> ErrorCategory {
        let msg_lower = error_message.to_lowercase();

        if msg_lower.contains("timeout")
            || msg_lower.contains("connection")
            || msg_lower.contains("network")
            || msg_lower.contains("rate limit")
            || msg_lower.contains("too many requests")
            || msg_lower.contains("temporarily")
        {
            ErrorCategory::Retryable
        } else if msg_lower.contains("not found")
            || msg_lower.contains("invalid")
            || msg_lower.contains("parameter")
            || msg_lower.contains("argument")
        {
            ErrorCategory::ParameterError
        } else if msg_lower.contains("permission")
            || msg_lower.contains("denied")
            || msg_lower.contains("unauthorized")
        {
            ErrorCategory::NeedsUserInput
        } else if msg_lower.contains("panic")
            || msg_lower.contains("fatal")
            || msg_lower.contains("crash")
        {
            ErrorCategory::Fatal
        } else {
            ErrorCategory::ToolError
        }
    }

    /// 生成恢复策略
    pub fn generate_recovery(
        &self,
        tool_name: &str,
        error_message: &str,
        attempt: usize,
    ) -> ErrorRecovery {
        let category = self.categorize_error(tool_name, error_message);
        let error_count = self.error_counts.get(tool_name).copied().unwrap_or(0);

        // 指数退避：delay = 2^(attempt-1) * 1000ms。attempt 是公开入参、可传 0，
        // 用 saturating 运算同时防下溢与乘积溢出（attempt=0 时取 2^0=1s 基准），
        // 避免 debug panic / release 回绕导致延迟失真。
        let retry_delay_ms = (1000u64
            .saturating_mul(2u64.saturating_pow((attempt.saturating_sub(1)) as u32)))
        .min(30000);
        match category {
            ErrorCategory::Retryable => ErrorRecovery {
                category,
                suggested_action: format!(
                    "临时错误，等待 {}ms 后重试 (第 {} 次)",
                    retry_delay_ms, attempt
                ),
                should_retry: true,
                max_retries: 3,
                retry_delay_ms,
                alternatives: vec!["使用备用 Provider".to_string()],
            },
            ErrorCategory::ParameterError => ErrorRecovery {
                category,
                suggested_action: "参数错误，请检查工具参数是否正确".to_string(),
                should_retry: true,
                max_retries: 2,
                retry_delay_ms: 500,
                alternatives: vec![
                    "检查参数格式".to_string(),
                    "尝试使用不同的参数值".to_string(),
                ],
            },
            ErrorCategory::ToolError => ErrorRecovery {
                category,
                suggested_action: format!("工具 {} 执行失败，可能不适合当前任务", tool_name),
                should_retry: error_count < 2,
                max_retries: 2,
                retry_delay_ms: 1000,
                alternatives: vec![
                    "尝试使用替代工具".to_string(),
                    "调整工具参数".to_string(),
                    "分解任务为更小的子任务".to_string(),
                ],
            },
            ErrorCategory::NeedsUserInput => ErrorRecovery {
                category,
                suggested_action: "需要用户提供额外信息或授权".to_string(),
                should_retry: false,
                max_retries: 0,
                retry_delay_ms: 0,
                alternatives: vec!["等待用户输入".to_string()],
            },
            ErrorCategory::Fatal => ErrorRecovery {
                category,
                suggested_action: "遇到致命错误，建议终止当前任务".to_string(),
                should_retry: false,
                max_retries: 0,
                retry_delay_ms: 0,
                alternatives: vec!["终止任务并报告错误".to_string()],
            },
        }
    }

    /// 记录错误
    pub fn record_error(&mut self, tool_name: &str) {
        let count = self.error_counts.entry(tool_name.to_string()).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// 重置工具错误计数
    pub fn reset_error_count(&mut self, tool_name: &str) {
        self.error_counts.remove(tool_name);
    }

    /// 是否超过最大错误数
    pub fn is_over_error_limit(&self) -> bool {
        self.error_counts.values().sum::<usize>() >= self.max_errors
    }

    /// 生成错误恢复提示词
    pub fn to_prompt_text(&self, tool_name: &str, error_message: &str, attempt: usize) -> String {
        let recovery = self.generate_recovery(tool_name, error_message, attempt);

        let mut text = String::from("<error_recovery>\n");
        text.push_str(&format!(
            "工具 {} 执行失败 (第 {} 次尝试)\n",
            tool_name, attempt
        ));
        text.push_str(&format!("错误: {}\n", error_message));
        text.push_str(&format!("建议操作: {}\n", recovery.suggested_action));

        if recovery.should_retry {
            text.push_str(&format!(
                "重试: 是 (最多 {} 次, 等待 {}ms)\n",
                recovery.max_retries, recovery.retry_delay_ms
            ));
        } else {
            text.push_str("重试: 否\n");
        }

        if !recovery.alternatives.is_empty() {
            text.push_str("替代方案:\n");
            for alt in &recovery.alternatives {
                text.push_str(&format!("  - {}\n", alt));
            }
        }

        text.push_str("</error_recovery>\n");
        text
    }
}

impl Default for ErrorRecoveryEngine {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 进度追踪
// =============================================================================

/// 进度追踪器
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    /// 总步骤数
    total_steps: usize,
    /// 已完成步骤数
    completed_steps: usize,
    /// 当前步骤描述
    current_step: Option<String>,
    /// 步骤耗时记录
    step_durations: Vec<u64>,
}

impl ProgressTracker {
    /// 创建进度追踪器
    pub fn new(total_steps: usize) -> Self {
        Self {
            total_steps,
            completed_steps: 0,
            current_step: None,
            step_durations: Vec::new(),
        }
    }

    /// 开始新步骤
    pub fn start_step(&mut self, description: &str) {
        self.current_step = Some(description.to_string());
    }

    /// 完成当前步骤
    pub fn complete_step(&mut self) {
        self.completed_steps = self.completed_steps.saturating_add(1);
        self.current_step = None;
    }

    /// 获取进度
    pub fn progress(&self) -> (usize, usize) {
        (self.completed_steps, self.total_steps)
    }

    /// 进度百分比
    pub fn percent(&self) -> f64 {
        if self.total_steps == 0 {
            100.0
        } else {
            (self.completed_steps as f64 / self.total_steps as f64) * 100.0
        }
    }

    /// 预估剩余时间
    pub fn estimated_remaining(&self) -> Option<std::time::Duration> {
        if self.completed_steps == 0 || self.step_durations.is_empty() {
            return None;
        }
        let avg_duration =
            self.step_durations.iter().sum::<u64>() / self.step_durations.len() as u64;
        let remaining = self.total_steps.saturating_sub(self.completed_steps);
        Some(std::time::Duration::from_millis(
            avg_duration.saturating_mul(remaining as u64),
        ))
    }

    /// 格式化进度条
    pub fn progress_bar(&self, width: usize) -> String {
        let filled = (self.completed_steps * width)
            .checked_div(self.total_steps)
            .unwrap_or(0);
        let empty = width.saturating_sub(filled);
        format!(
            "[{}{}] {}/{}",
            "█".repeat(filled),
            "░".repeat(empty),
            self.completed_steps,
            self.total_steps
        )
    }
}

// =============================================================================
// 嵌套代理系统 (Nested Agents / Sub-Agent Scheduling)
// =============================================================================
// Nested Agent 和 Sub-Agent 调度设计：
// - 主 Agent 可以派生子 Agent 处理特定子任务
// - 子 Agent 拥有独立的上下文窗口
// - 支持并行派发和结果合并
// - 优先级调度和资源限制
// - 委托模式：将复杂任务分解并委托给专业子 Agent

/// 子代理定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NestedAgentDefinition {
    /// 代理 ID
    pub id: String,
    /// 代理名称
    pub name: String,
    /// 代理描述
    pub description: String,
    /// 代理角色（如 "code-reviewer", "test-generator"）
    pub role: String,
    /// 系统提示词
    pub system_prompt: String,
    /// 允许的工具列表
    pub allowed_tools: Vec<String>,
    /// 最大迭代次数
    pub max_iterations: u32,
    /// 是否只读
    #[serde(default)]
    pub read_only: bool,
    /// 优先级（1-10）
    #[serde(default)]
    pub priority: u8,
    /// 超时（秒）
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// 子代理任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NestedAgentTask {
    /// 任务 ID
    pub id: String,
    /// 父代理 ID
    pub parent_agent_id: String,
    /// 子代理定义
    pub agent: NestedAgentDefinition,
    /// 任务描述
    pub task_description: String,
    /// 任务上下文
    pub context: String,
    /// 任务状态
    pub status: NestedAgentTaskStatus,
    /// 任务结果
    pub result: Option<NestedAgentResult>,
    /// 创建时间
    pub created_at: String,
    /// 完成时间
    pub completed_at: Option<String>,
    /// 依赖的任务 ID 列表
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 任务优先级
    #[serde(default)]
    pub priority: u8,
}

/// 子代理任务状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NestedAgentTaskStatus {
    /// 等待调度
    Queued,
    /// 执行中
    Running,
    /// 已完成
    Completed,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
}

/// 子代理执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NestedAgentResult {
    /// 是否成功
    pub success: bool,
    /// 结果摘要
    pub summary: String,
    /// 详细输出
    pub output: String,
    /// 使用的工具调用列表
    pub tools_used: Vec<String>,
    /// 迭代次数
    pub iterations: u32,
    /// Token 消耗
    pub tokens_used: u64,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
    /// 发现的文件列表
    #[serde(default)]
    pub files_touched: Vec<String>,
    /// 错误信息
    #[serde(default)]
    pub error: Option<String>,
}

/// 嵌套代理调度器
///
/// 管理子代理的创建、调度、执行和结果收集。
/// 支持：
/// - 优先级调度
/// - 并行执行（受最大并发数限制）
/// - 依赖管理（任务 A 依赖任务 B 的结果）
/// - 超时控制
/// - 资源限制
pub struct NestedAgentScheduler {
    /// 任务队列
    task_queue: VecDeque<NestedAgentTask>,
    /// 已完成任务
    completed_tasks: HashMap<String, NestedAgentTask>,
    /// 运行中任务
    running_tasks: HashMap<String, NestedAgentTask>,
    /// 最大并发数
    max_concurrent: usize,
    /// 当前运行数
    current_running: usize,
    /// 总提交数
    total_submitted: u64,
    /// 总完成数
    total_completed: u64,
    /// 总失败数
    total_failed: u64,
    /// 任务结果缓存
    result_cache: HashMap<String, NestedAgentResult>,
}

impl NestedAgentScheduler {
    /// 创建调度器
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            task_queue: VecDeque::new(),
            completed_tasks: HashMap::new(),
            running_tasks: HashMap::new(),
            max_concurrent,
            current_running: 0,
            total_submitted: 0,
            total_completed: 0,
            total_failed: 0,
            result_cache: HashMap::new(),
        }
    }

    /// 提交子代理任务
    pub fn submit_task(&mut self, task: NestedAgentTask) -> String {
        let task_id = task.id.clone();
        info!(
            "提交嵌套代理任务: id={}, role={}, priority={}",
            task_id, task.agent.role, task.priority
        );
        self.task_queue.push_back(task);
        self.total_submitted += 1;
        self.sort_queue_by_priority();
        task_id
    }

    /// 创建并提交子代理任务
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_agent(
        &mut self,
        parent_id: impl Into<String>,
        role: impl Into<String>,
        name: impl Into<String>,
        task_description: impl Into<String>,
        context: impl Into<String>,
        allowed_tools: Vec<String>,
        max_iterations: u32,
        priority: u8,
    ) -> String {
        let role_str = role.into();
        let agent = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            description: format!("子代理: {}", role_str),
            role: role_str.clone(),
            system_prompt: format!(
                "你是专业的 {}，负责完成分配给你的子任务。请专注角色、高效完成。",
                role_str
            ),
            allowed_tools,
            max_iterations,
            read_only: false,
            priority,
            timeout_secs: Some(300),
        };

        let task = NestedAgentTask {
            id: uuid::Uuid::new_v4().to_string(),
            parent_agent_id: parent_id.into(),
            agent,
            task_description: task_description.into(),
            context: context.into(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: Vec::new(),
            priority,
        };

        self.submit_task(task)
    }

    /// 获取下一批可执行的任务
    pub fn next_batch(&self) -> Vec<&NestedAgentTask> {
        let available = self.max_concurrent.saturating_sub(self.current_running);
        if available == 0 {
            return Vec::new();
        }

        // 依赖只有「真正完成」才能解锁后继：Failed/Cancelled 也存放在
        // completed_tasks 里，直接用 keys() 会让依赖失败任务的后继继续被调度。
        let completed_ids: Vec<&str> = self
            .completed_tasks
            .iter()
            .filter(|(_, task)| task.status == NestedAgentTaskStatus::Completed)
            .map(|(id, _)| id.as_str())
            .collect();

        self.task_queue
            .iter()
            .filter(|task| {
                task.depends_on
                    .iter()
                    .all(|dep_id| completed_ids.contains(&dep_id.as_str()))
            })
            .take(available)
            .collect()
    }

    /// 标记任务开始执行
    pub fn start_task(&mut self, task_id: &str) -> Option<NestedAgentTask> {
        if let Some(pos) = self.task_queue.iter().position(|t| t.id == task_id) {
            let mut task = self
                .task_queue
                .remove(pos)
                .expect("start_task: position 由 position() 返回，保证存在");
            task.status = NestedAgentTaskStatus::Running;
            self.current_running += 1;
            let task_clone = task.clone();
            self.running_tasks.insert(task_id.to_string(), task);
            Some(task_clone)
        } else {
            None
        }
    }

    /// 标记任务完成
    pub fn complete_task(&mut self, task_id: &str, result: NestedAgentResult) {
        if let Some(mut task) = self.running_tasks.remove(task_id) {
            task.status = if result.success {
                NestedAgentTaskStatus::Completed
            } else {
                NestedAgentTaskStatus::Failed
            };
            task.result = Some(result.clone());
            task.completed_at = Some(chrono::Utc::now().to_rfc3339());

            if result.success {
                self.total_completed += 1;
            } else {
                self.total_failed += 1;
            }

            self.result_cache.insert(task_id.to_string(), result);
            self.completed_tasks.insert(task_id.to_string(), task);
            self.current_running = self.current_running.saturating_sub(1);
        }
    }

    /// 取消任务
    pub fn cancel_task(&mut self, task_id: &str) -> bool {
        // 从队列中移除
        if let Some(pos) = self.task_queue.iter().position(|t| t.id == task_id) {
            let mut task = self.task_queue.remove(pos).unwrap();
            task.status = NestedAgentTaskStatus::Cancelled;
            self.completed_tasks.insert(task_id.to_string(), task);
            return true;
        }
        // 从运行中移除
        if let Some(mut task) = self.running_tasks.remove(task_id) {
            task.status = NestedAgentTaskStatus::Cancelled;
            self.completed_tasks.insert(task_id.to_string(), task);
            self.current_running = self.current_running.saturating_sub(1);
            return true;
        }
        false
    }

    /// 聚合所有已完成任务的结果
    pub fn aggregate_results(&self) -> Vec<&NestedAgentResult> {
        self.completed_tasks
            .values()
            .filter_map(|t| t.result.as_ref())
            .collect()
    }

    /// 生成结果摘要
    pub fn result_summary(&self) -> String {
        let mut summary = String::from("## 嵌套代理执行摘要\n\n");
        summary.push_str(&format!(
            "总任务: {} | 完成: {} | 失败: {} | 队列中: {}\n\n",
            self.total_submitted,
            self.total_completed,
            self.total_failed,
            self.task_queue.len()
        ));

        for task in self.completed_tasks.values() {
            let status_icon = match task.status {
                NestedAgentTaskStatus::Completed => "✅",
                NestedAgentTaskStatus::Failed => "❌",
                NestedAgentTaskStatus::Cancelled => "⏭️",
                _ => "❓",
            };
            summary.push_str(&format!(
                "{} **{}** ({}) - {}\n",
                status_icon,
                task.agent.name,
                task.agent.role,
                task.task_description.chars().take(100).collect::<String>()
            ));
            if let Some(ref result) = task.result {
                summary.push_str(&format!(
                    "  耗时: {}ms | Token: {} | 工具调用: {}\n",
                    result.duration_ms,
                    result.tokens_used,
                    result.tools_used.len()
                ));
                if !result.success {
                    if let Some(ref err) = result.error {
                        summary.push_str(&format!("  错误: {}\n", err));
                    }
                }
            }
        }

        summary
    }

    /// 是否有待处理的任务
    pub fn has_pending(&self) -> bool {
        !self.task_queue.is_empty()
    }

    /// 获取统计信息
    pub fn stats(&self) -> NestedAgentStats {
        NestedAgentStats {
            total_submitted: self.total_submitted,
            total_completed: self.total_completed,
            total_failed: self.total_failed,
            queued: self.task_queue.len() as u64,
            running: self.current_running as u64,
            max_concurrent: self.max_concurrent as u64,
        }
    }

    /// 获取任务结果
    pub fn get_result(&self, task_id: &str) -> Option<&NestedAgentResult> {
        self.result_cache.get(task_id)
    }

    /// 按优先级排序队列
    fn sort_queue_by_priority(&mut self) {
        let mut tasks: Vec<_> = self.task_queue.drain(..).collect();
        tasks.sort_by_key(|b| std::cmp::Reverse(b.priority));
        self.task_queue = tasks.into();
    }
}

/// 嵌套代理统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NestedAgentStats {
    pub total_submitted: u64,
    pub total_completed: u64,
    pub total_failed: u64,
    pub queued: u64,
    pub running: u64,
    pub max_concurrent: u64,
}

// =============================================================================
// 委托模式 (Delegation Patterns)
// =============================================================================

/// 委托模式定义
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationPattern {
    /// 搜索委托：将搜索任务委托给专门的搜索代理
    Search,
    /// 审查委托：将代码审查委托给审查代理
    Review,
    /// 测试委托：将测试生成委托给测试代理
    Test,
    /// 重构委托：将重构任务委托给重构代理
    Refactor,
    /// 文档委托：将文档编写委托给文档代理
    Document,
    /// 并行委托：将任务拆分为多个并行子任务
    Parallel,
    /// 管道委托：按顺序执行的委托链
    Pipeline,
    /// 自定义委托
    Custom,
}

/// 委托任务构建器
pub struct DelegationBuilder {
    parent_id: String,
    tasks: Vec<NestedAgentTask>,
}

impl DelegationBuilder {
    /// 创建委托构建器
    pub fn new(_pattern: DelegationPattern, parent_id: impl Into<String>) -> Self {
        Self {
            parent_id: parent_id.into(),
            tasks: Vec::new(),
        }
    }

    /// 添加搜索子代理
    pub fn add_search_agent(
        mut self,
        query: impl Into<String>,
        context: impl Into<String>,
    ) -> Self {
        let agent = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: "搜索代理".to_string(),
            description: "专门负责代码搜索的子代理".to_string(),
            role: "code-searcher".to_string(),
            system_prompt:
                "你是专业的代码搜索代理。请用搜索工具在代码库中高效定位相关文件和代码片段。"
                    .to_string(),
            allowed_tools: vec![
                "search_code".to_string(),
                "read_file".to_string(),
                "grep".to_string(),
                "glob".to_string(),
            ],
            max_iterations: 10,
            read_only: true,
            priority: 8,
            timeout_secs: Some(120),
        };

        self.tasks.push(NestedAgentTask {
            id: uuid::Uuid::new_v4().to_string(),
            parent_agent_id: self.parent_id.clone(),
            agent,
            task_description: query.into(),
            context: context.into(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: Vec::new(),
            priority: 8,
        });
        self
    }

    /// 添加审查子代理
    pub fn add_review_agent(
        mut self,
        file_path: impl Into<String>,
        context: impl Into<String>,
    ) -> Self {
        let agent = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: "审查代理".to_string(),
            description: "专门负责代码审查的子代理".to_string(),
            role: "code-reviewer".to_string(),
            system_prompt:
                "你是专业的代码审查代理。请审查代码中的潜在问题、bug、安全漏洞和风格问题。"
                    .to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "grep".to_string(),
                "search_code".to_string(),
            ],
            max_iterations: 15,
            read_only: true,
            priority: 6,
            timeout_secs: Some(180),
        };

        self.tasks.push(NestedAgentTask {
            id: uuid::Uuid::new_v4().to_string(),
            parent_agent_id: self.parent_id.clone(),
            agent,
            task_description: format!("审查文件: {}", file_path.into()),
            context: context.into(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: Vec::new(),
            priority: 6,
        });
        self
    }

    /// 添加测试生成子代理
    pub fn add_test_agent(mut self, target: impl Into<String>, context: impl Into<String>) -> Self {
        let agent = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: "测试代理".to_string(),
            description: "专门负责测试生成的子代理".to_string(),
            role: "test-generator".to_string(),
            system_prompt: "你是专业的测试生成代理。请为指定代码生成全面的单元测试和集成测试，覆盖边界情况和错误路径。".to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "edit_file".to_string(),
                "execute_command".to_string(),
                "search_code".to_string(),
            ],
            max_iterations: 20,
            read_only: false,
            priority: 7,
            timeout_secs: Some(300),
        };

        self.tasks.push(NestedAgentTask {
            id: uuid::Uuid::new_v4().to_string(),
            parent_agent_id: self.parent_id.clone(),
            agent,
            task_description: format!("为 {} 生成测试", target.into()),
            context: context.into(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: Vec::new(),
            priority: 7,
        });
        self
    }

    /// 构建委托任务列表
    pub fn build(self) -> Vec<NestedAgentTask> {
        self.tasks
    }

    /// 提交到调度器
    pub fn submit_to(self, scheduler: &mut NestedAgentScheduler) -> Vec<String> {
        let mut ids = Vec::new();
        for task in self.tasks {
            let id = task.id.clone();
            scheduler.submit_task(task);
            ids.push(id);
        }
        ids
    }
}

// =============================================================================
// Agent 循环改进集成
// =============================================================================

/// Agent 循环改进管理器（统一管理所有改进）
pub struct AgentLoopImprovements {
    /// 反思引擎
    pub reflection: ReflectionEngine,
    /// 规划引擎
    pub planning: PlanningEngine,
    /// 错误恢复引擎
    pub error_recovery: ErrorRecoveryEngine,
    /// 进度追踪器
    pub progress: Option<ProgressTracker>,
    /// 嵌套代理调度器
    pub nested_agent_scheduler: Option<NestedAgentScheduler>,
    /// 是否启用反思
    pub enable_reflection: bool,
    /// 是否启用规划
    pub enable_planning: bool,
    /// 是否启用错误恢复
    pub enable_error_recovery: bool,
    /// 是否启用嵌套代理
    pub enable_nested_agents: bool,
}

impl AgentLoopImprovements {
    /// 创建（默认启用所有改进）
    pub fn new() -> Self {
        Self {
            reflection: ReflectionEngine::new(),
            planning: PlanningEngine::new(),
            error_recovery: ErrorRecoveryEngine::new(),
            progress: None,
            nested_agent_scheduler: Some(NestedAgentScheduler::new(4)),
            enable_reflection: true,
            enable_planning: true,
            enable_error_recovery: true,
            enable_nested_agents: true,
        }
    }

    /// 禁用所有改进
    pub fn disabled() -> Self {
        Self {
            reflection: ReflectionEngine::new(),
            planning: PlanningEngine::new(),
            error_recovery: ErrorRecoveryEngine::new(),
            progress: None,
            nested_agent_scheduler: None,
            enable_reflection: false,
            enable_planning: false,
            enable_error_recovery: false,
            enable_nested_agents: false,
        }
    }

    /// 工具执行后处理
    pub fn after_tool_execution(
        &mut self,
        tool_name: &str,
        success: bool,
        output: &str,
        attempt: usize,
        max_attempts: usize,
    ) {
        if self.enable_reflection {
            let reflection = self.reflection.analyze_tool_result(
                tool_name,
                success,
                output,
                attempt,
                max_attempts,
            );
            self.reflection.record(reflection);
        }

        if !success && self.enable_error_recovery {
            self.error_recovery.record_error(tool_name);
        }
    }

    /// 生成注入到系统提示的改进文本
    pub fn to_prompt_text(&self) -> String {
        let mut text = String::new();

        // 反思
        if self.enable_reflection {
            let reflection_text = self.reflection.to_prompt_text();
            if !reflection_text.is_empty() {
                text.push_str(&reflection_text);
            }
        }

        // 规划
        if self.enable_planning {
            let plan_text = self.planning.to_prompt_text();
            if !plan_text.is_empty() {
                text.push_str(&plan_text);
            }
        }

        // 进度
        if let Some(ref progress) = self.progress {
            text.push_str(&format!(
                "<progress>\n{}\n进度: {:.0}%\n</progress>\n",
                progress.progress_bar(20),
                progress.percent()
            ));
        }

        // 嵌套代理状态
        if self.enable_nested_agents {
            if let Some(ref scheduler) = self.nested_agent_scheduler {
                let stats = scheduler.stats();
                if stats.total_submitted > 0 {
                    text.push_str(&format!(
                        "<nested_agents>\n子代理: 已提交 {} | 已完成 {} | 失败 {} | 运行中 {} | 队列中 {}\n</nested_agents>\n",
                        stats.total_submitted,
                        stats.total_completed,
                        stats.total_failed,
                        stats.running,
                        stats.queued,
                    ));
                }
            }
        }

        text
    }

    /// 生成错误恢复提示词
    pub fn error_recovery_prompt(
        &self,
        tool_name: &str,
        error_message: &str,
        attempt: usize,
    ) -> String {
        if self.enable_error_recovery {
            self.error_recovery
                .to_prompt_text(tool_name, error_message, attempt)
        } else {
            String::new()
        }
    }

    /// 派生子代理执行任务
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_sub_agent(
        &mut self,
        parent_id: impl Into<String>,
        role: impl Into<String>,
        name: impl Into<String>,
        task_description: impl Into<String>,
        context: impl Into<String>,
        allowed_tools: Vec<String>,
        max_iterations: u32,
        priority: u8,
    ) -> Option<String> {
        if !self.enable_nested_agents {
            return None;
        }
        self.nested_agent_scheduler.as_mut().map(|scheduler| {
            scheduler.spawn_agent(
                parent_id,
                role,
                name,
                task_description,
                context,
                allowed_tools,
                max_iterations,
                priority,
            )
        })
    }

    /// 创建委托任务并提交到调度器
    pub fn delegate(
        &mut self,
        pattern: DelegationPattern,
        parent_id: impl Into<String>,
    ) -> DelegationBuilder {
        DelegationBuilder::new(pattern, parent_id)
    }

    /// 获取下一批可执行的子代理任务
    pub fn next_sub_agent_batch(&self) -> Vec<&NestedAgentTask> {
        if let Some(ref scheduler) = self.nested_agent_scheduler {
            scheduler.next_batch()
        } else {
            Vec::new()
        }
    }

    /// 标记子代理任务开始执行
    pub fn start_sub_agent_task(&mut self, task_id: &str) -> Option<NestedAgentTask> {
        if let Some(ref mut scheduler) = self.nested_agent_scheduler {
            scheduler.start_task(task_id)
        } else {
            None
        }
    }

    /// 标记子代理任务完成
    pub fn complete_sub_agent_task(&mut self, task_id: &str, result: NestedAgentResult) {
        if let Some(ref mut scheduler) = self.nested_agent_scheduler {
            scheduler.complete_task(task_id, result);
        }
    }

    /// 获取子代理执行摘要
    pub fn sub_agent_summary(&self) -> String {
        if let Some(ref scheduler) = self.nested_agent_scheduler {
            scheduler.result_summary()
        } else {
            String::new()
        }
    }

    /// 获取子代理统计
    pub fn sub_agent_stats(&self) -> Option<NestedAgentStats> {
        self.nested_agent_scheduler.as_ref().map(|s| s.stats())
    }

    /// 是否还有待处理的子代理任务
    pub fn has_pending_sub_agents(&self) -> bool {
        self.nested_agent_scheduler
            .as_ref()
            .map(|s| s.has_pending())
            .unwrap_or(false)
    }
}

impl Default for AgentLoopImprovements {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reflection_engine() {
        let mut engine = ReflectionEngine::new();

        engine.record(Reflection::success(
            "测试成功",
            vec!["继续下一步".to_string()],
        ));
        assert!(!engine.should_change_strategy());
        assert!(engine.current_confidence() > 0.7);

        for _ in 0..3 {
            engine.record(Reflection::failure(
                "测试失败",
                vec!["需要调整".to_string()],
                Some("使用替代方案".to_string()),
            ));
        }
        assert!(engine.should_change_strategy());
    }

    #[test]
    fn test_planning_engine() {
        let mut engine = PlanningEngine::new();
        let steps = vec![
            PlanStep {
                index: 0,
                description: "步骤1".to_string(),
                tools: vec!["read_file".to_string()],
                expected_result: "文件内容".to_string(),
                dependencies: vec![],
                status: PlanStepStatus::Pending,
                estimated_tokens: 0,
                actual_duration_ms: 0,
            },
            PlanStep {
                index: 1,
                description: "步骤2".to_string(),
                tools: vec!["edit_file".to_string()],
                expected_result: "写入成功".to_string(),
                dependencies: vec![0],
                status: PlanStepStatus::Pending,
                estimated_tokens: 0,
                actual_duration_ms: 0,
            },
        ];

        engine.create_plan("测试计划", steps);
        assert_eq!(engine.next_pending_step_index(), Some(0));

        engine.start_step(0);
        engine.complete_step(0, 100);
        assert_eq!(engine.next_pending_step_index(), Some(1));
        assert_eq!(engine.progress(), Some((1, 2)));
    }

    #[test]
    fn test_error_categorization() {
        let engine = ErrorRecoveryEngine::new();

        assert_eq!(
            engine.categorize_error("test", "connection timeout"),
            ErrorCategory::Retryable
        );
        assert_eq!(
            engine.categorize_error("test", "rate limit exceeded"),
            ErrorCategory::Retryable
        );
        assert_eq!(
            engine.categorize_error("test", "file not found"),
            ErrorCategory::ParameterError
        );
        assert_eq!(
            engine.categorize_error("test", "permission denied"),
            ErrorCategory::NeedsUserInput
        );
        assert_eq!(
            engine.categorize_error("test", "fatal error: panic"),
            ErrorCategory::Fatal
        );
    }

    #[test]
    fn test_error_recovery() {
        let mut engine = ErrorRecoveryEngine::new();

        let recovery = engine.generate_recovery("test", "connection timeout", 1);
        assert!(recovery.should_retry);
        assert_eq!(recovery.max_retries, 3);

        let recovery = engine.generate_recovery("test", "permission denied", 1);
        assert!(!recovery.should_retry);

        engine.record_error("test");
        engine.record_error("test");
        assert_eq!(engine.error_counts.get("test"), Some(&2));
        engine.reset_error_count("test");
        assert!(!engine.error_counts.contains_key("test"));
    }

    #[test]
    fn test_error_recovery_retry_delay_saturates() {
        let engine = ErrorRecoveryEngine::new();

        // attempt=0 曾触发 u32 下溢（debug panic / release 回绕后 pow overflow）
        assert_eq!(
            engine
                .generate_recovery("test", "connection timeout", 0)
                .retry_delay_ms,
            1000
        );
        // 正常指数增长直至 30s 上限
        assert_eq!(
            engine
                .generate_recovery("test", "connection timeout", 2)
                .retry_delay_ms,
            2000
        );
        assert_eq!(
            engine
                .generate_recovery("test", "connection timeout", 6)
                .retry_delay_ms,
            30000
        );
        // 极端 attempt 下乘积也必须饱和，不能 panic 或回绕出小延迟
        assert_eq!(
            engine
                .generate_recovery("test", "connection timeout", usize::MAX)
                .retry_delay_ms,
            30000
        );
    }

    #[test]
    fn test_progress_tracker() {
        let mut tracker = ProgressTracker::new(5);
        assert_eq!(tracker.progress(), (0, 5));
        assert_eq!(tracker.percent(), 0.0);

        tracker.complete_step();
        tracker.complete_step();
        assert_eq!(tracker.progress(), (2, 5));
        assert_eq!(tracker.percent(), 40.0);

        let bar = tracker.progress_bar(10);
        assert!(bar.contains("████"));
        assert!(bar.contains("2/5"));
    }

    #[test]
    fn test_agent_loop_improvements() {
        let mut improvements = AgentLoopImprovements::new();

        // 模拟工具执行成功
        improvements.after_tool_execution("read_file", true, "file content", 1, 3);
        assert!(!improvements.reflection.should_change_strategy());

        // 模拟工具执行失败
        improvements.after_tool_execution("edit_file", false, "permission denied", 1, 3);

        let prompt = improvements.to_prompt_text();
        assert!(!prompt.is_empty());
    }

    #[test]
    fn test_parse_plan_from_text() {
        let mut engine = PlanningEngine::new();
        let text = "1. 读取文件
2. 分析内容
3. 修改代码
4. 运行测试";

        let plan = engine.parse_plan_from_text("测试", text);
        assert_eq!(plan.total_steps, 4);
        assert_eq!(plan.steps[0].description, "读取文件");
        assert_eq!(plan.steps[3].description, "运行测试");
    }

    // =========================================================================
    // 嵌套代理测试
    // =========================================================================

    #[test]
    fn test_nested_agent_scheduler_basic() {
        let mut scheduler = NestedAgentScheduler::new(2);

        // 提交任务
        let task_id = scheduler.spawn_agent(
            "parent-1",
            "code-reviewer",
            "审查代理",
            "审查 main.rs",
            "审查文件内容",
            vec!["read_file".to_string(), "grep".to_string()],
            10,
            5,
        );

        assert!(!task_id.is_empty());
        assert_eq!(scheduler.stats().total_submitted, 1);
        assert_eq!(scheduler.stats().queued, 1);
        assert!(scheduler.has_pending());
    }

    #[test]
    fn test_nested_agent_scheduler_priority() {
        let mut scheduler = NestedAgentScheduler::new(2);

        // 先提交低优先级
        scheduler.spawn_agent(
            "parent-1",
            "reviewer",
            "低优先级",
            "任务1",
            "context",
            vec!["read_file".to_string()],
            5,
            3,
        );

        // 再提交高优先级
        scheduler.spawn_agent(
            "parent-1",
            "searcher",
            "高优先级",
            "任务2",
            "context",
            vec!["search_code".to_string()],
            5,
            9,
        );

        // 高优先级应该排在前面
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 2);
        // 第一个应该是高优先级（9 > 3）
        assert_eq!(batch[0].priority, 9);
        assert_eq!(batch[1].priority, 3);
    }

    #[test]
    fn test_nested_agent_scheduler_lifecycle() {
        let mut scheduler = NestedAgentScheduler::new(2);

        let task_id = scheduler.spawn_agent(
            "parent-1",
            "tester",
            "测试代理",
            "测试任务",
            "context",
            vec!["test".to_string()],
            5,
            5,
        );

        // 开始任务
        let task = scheduler.start_task(&task_id);
        assert!(task.is_some());
        assert_eq!(scheduler.stats().running, 1);

        // 完成任务
        let result = NestedAgentResult {
            success: true,
            summary: "测试完成".to_string(),
            output: "所有测试通过".to_string(),
            tools_used: vec!["test".to_string()],
            iterations: 3,
            tokens_used: 500,
            duration_ms: 1000,
            files_touched: vec!["test.rs".to_string()],
            error: None,
        };
        scheduler.complete_task(&task_id, result);

        assert_eq!(scheduler.stats().total_completed, 1);
        assert_eq!(scheduler.stats().running, 0);
        assert!(!scheduler.has_pending());

        let summary = scheduler.result_summary();
        assert!(summary.contains("测试任务"));
    }

    #[test]
    fn test_nested_agent_scheduler_dependency() {
        let mut scheduler = NestedAgentScheduler::new(2);

        let task_a_id = scheduler.spawn_agent(
            "parent-1",
            "searcher",
            "搜索",
            "先搜索",
            "context",
            vec!["search_code".to_string()],
            5,
            5,
        );

        // 任务B依赖任务A
        let agent_b = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: "分析代理".to_string(),
            description: "分析搜索结果".to_string(),
            role: "analyzer".to_string(),
            system_prompt: "分析".to_string(),
            allowed_tools: vec!["read_file".to_string()],
            max_iterations: 5,
            read_only: true,
            priority: 5,
            timeout_secs: Some(120),
        };
        let task_b = NestedAgentTask {
            id: uuid::Uuid::new_v4().to_string(),
            parent_agent_id: "parent-1".to_string(),
            agent: agent_b,
            task_description: "分析结果".to_string(),
            context: "context".to_string(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: vec![task_a_id.clone()],
            priority: 5,
        };
        scheduler.submit_task(task_b);

        // 任务B依赖任务A，A还没完成，所以B不应该出现在next_batch中
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].id, task_a_id);

        // 完成任务A
        let task_a = scheduler.start_task(&task_a_id).unwrap();
        assert_eq!(task_a.id, task_a_id);
        let result = NestedAgentResult {
            success: true,
            summary: "搜索完成".to_string(),
            output: "找到3个文件".to_string(),
            tools_used: vec!["search_code".to_string()],
            iterations: 2,
            tokens_used: 200,
            duration_ms: 500,
            files_touched: Vec::new(),
            error: None,
        };
        scheduler.complete_task(&task_a_id, result);

        // 现在任务B应该可以被调度了
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 1);
    }

    #[test]
    fn test_nested_agent_scheduler_cancel() {
        let mut scheduler = NestedAgentScheduler::new(2);

        let task_id = scheduler.spawn_agent(
            "parent-1",
            "tester",
            "测试",
            "任务",
            "context",
            vec!["test".to_string()],
            5,
            5,
        );

        assert!(scheduler.cancel_task(&task_id));
        assert!(!scheduler.has_pending());
    }

    #[test]
    fn test_delegation_builder() {
        let _scheduler = NestedAgentScheduler::new(4);
        let builder = DelegationBuilder::new(DelegationPattern::Search, "parent-1");

        let tasks = builder
            .add_search_agent("搜索 Rust 文件", "查找所有 .rs 文件")
            .add_review_agent("src/main.rs", "审查入口文件")
            .add_test_agent("src/lib.rs", "为库代码生成测试")
            .build();

        assert_eq!(tasks.len(), 3);

        let ids: Vec<String> = tasks.iter().map(|t| t.agent.role.clone()).collect();
        assert!(ids.contains(&"code-searcher".to_string()));
        assert!(ids.contains(&"code-reviewer".to_string()));
        assert!(ids.contains(&"test-generator".to_string()));
    }

    #[test]
    fn test_agent_loop_improvements_with_nested_agents() {
        let mut improvements = AgentLoopImprovements::new();

        // 派生子代理
        let task_id = improvements.spawn_sub_agent(
            "main-agent",
            "code-reviewer",
            "审查代理",
            "审查代码质量",
            "请审查 src/main.rs",
            vec!["read_file".to_string(), "grep".to_string()],
            10,
            5,
        );
        assert!(task_id.is_some());
        assert!(improvements.has_pending_sub_agents());

        let stats = improvements.sub_agent_stats();
        assert!(stats.is_some());
        assert_eq!(stats.unwrap().total_submitted, 1);

        // 启动子代理任务
        let task_id_str = task_id.clone().unwrap();
        let started = improvements.start_sub_agent_task(&task_id_str);
        assert!(started.is_some());

        // 完成子代理任务
        let result = NestedAgentResult {
            success: true,
            summary: "审查完成".to_string(),
            output: "未发现问题".to_string(),
            tools_used: vec!["read_file".to_string()],
            iterations: 2,
            tokens_used: 300,
            duration_ms: 800,
            files_touched: vec!["src/main.rs".to_string()],
            error: None,
        };
        improvements.complete_sub_agent_task(&task_id_str, result);

        let summary = improvements.sub_agent_summary();
        assert!(summary.contains("审查代码质量"));

        // 检查 prompt 中包含嵌套代理信息
        let prompt = improvements.to_prompt_text();
        assert!(prompt.contains("nested_agents"));
        assert!(prompt.contains("已提交 1"));
    }

    #[test]
    fn test_nested_agent_disabled() {
        let improvements = AgentLoopImprovements::disabled();

        // 禁用时不应该能派生子代理
        assert!(!improvements.enable_nested_agents);
        assert!(improvements.nested_agent_scheduler.is_none());
        assert!(!improvements.has_pending_sub_agents());
        assert!(improvements.sub_agent_stats().is_none());
        assert!(improvements.sub_agent_summary().is_empty());
    }

    #[test]
    fn test_nested_agent_scheduler_max_concurrent() {
        let mut scheduler = NestedAgentScheduler::new(1); // 最大并发1

        // 提交3个任务
        let id1 = scheduler.spawn_agent("p", "r1", "n1", "t1", "c", vec![], 5, 5);
        let id2 = scheduler.spawn_agent("p", "r2", "n2", "t2", "c", vec![], 5, 5);
        scheduler.spawn_agent("p", "r3", "n3", "t3", "c", vec![], 5, 5);

        // 最大并发1，只能获取1个任务
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 1);

        // 启动第一个任务
        scheduler.start_task(&id1);
        // 现在没有可用的并发槽位
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 0);

        // 完成第一个任务
        let result = NestedAgentResult {
            success: true,
            summary: "done".to_string(),
            output: "done".to_string(),
            tools_used: vec![],
            iterations: 1,
            tokens_used: 100,
            duration_ms: 100,
            files_touched: vec![],
            error: None,
        };
        scheduler.complete_task(&id1, result);

        // 现在可以获取下一个任务
        let batch = scheduler.next_batch();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].id, id2);
    }

    #[test]
    fn failed_dependency_does_not_unlock_dependent_task() {
        // 回归：completed_tasks 同时存 Failed/Cancelled，旧实现用 keys() 解锁后继。
        let mut scheduler = NestedAgentScheduler::new(2);
        let a_id = scheduler.spawn_agent("p", "searcher", "A", "A", "ctx", vec![], 5, 5);
        let b_agent = NestedAgentDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: "B".to_string(),
            description: "依赖 A".to_string(),
            role: "analyzer".to_string(),
            system_prompt: "x".to_string(),
            allowed_tools: vec![],
            max_iterations: 5,
            read_only: true,
            priority: 5,
            timeout_secs: Some(60),
        };
        let b_id = uuid::Uuid::new_v4().to_string();
        scheduler.submit_task(NestedAgentTask {
            id: b_id.clone(),
            parent_agent_id: "p".to_string(),
            agent: b_agent,
            task_description: "B".to_string(),
            context: "ctx".to_string(),
            status: NestedAgentTaskStatus::Queued,
            result: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            depends_on: vec![a_id.clone()],
            priority: 5,
        });
        assert!(scheduler.start_task(&a_id).is_some());
        scheduler.complete_task(
            &a_id,
            NestedAgentResult {
                success: false,
                summary: "失败".to_string(),
                output: String::new(),
                tools_used: vec![],
                iterations: 1,
                tokens_used: 10,
                duration_ms: 1,
                files_touched: vec![],
                error: Some("boom".to_string()),
            },
        );
        let batch = scheduler.next_batch();
        assert!(
            batch.iter().all(|t| t.id != b_id),
            "依赖任务失败时后继不得被调度"
        );
    }
}
