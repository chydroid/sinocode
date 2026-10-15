// =============================================================================
// SinoCode Core - Max Mode（并行 best-of-N 推理 + Judge 评选）
// =============================================================================
// 借鉴 MiMo-Code 的 Max Mode：
// 1. 对同一问题并行生成 N 条推理路径
// 2. 由独立 Judge 模型按多维评分标准评估
// 3. 选出最佳答案（综合得分最高）
// 4. 失败的尝试仍可保留为"备选方案"
//
// 适用场景：
//   - 复杂 Bug 定位（多种假设并行验证）
//   - 重构方案选择（多方案对比）
//   - 算法实现（多种实现路径对比）
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::{info, warn};

/// Max Mode 评分维度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreDimension {
    /// 正确性
    Correctness,
    /// 完整性
    Completeness,
    /// 代码质量
    CodeQuality,
    /// 性能
    Performance,
    /// 可读性
    Readability,
    /// 安全性
    Security,
}

impl ScoreDimension {
    /// 转为字符串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Correctness => "correctness",
            Self::Completeness => "completeness",
            Self::CodeQuality => "code_quality",
            Self::Performance => "performance",
            Self::Readability => "readability",
            Self::Security => "security",
        }
    }

    /// 默认权重
    pub fn default_weight(&self) -> f64 {
        match self {
            Self::Correctness => 0.35,
            Self::Completeness => 0.20,
            Self::CodeQuality => 0.15,
            Self::Performance => 0.10,
            Self::Readability => 0.10,
            Self::Security => 0.10,
        }
    }

    /// 从字符串解析
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "correctness" => Some(Self::Correctness),
            "completeness" => Some(Self::Completeness),
            "code_quality" => Some(Self::CodeQuality),
            "performance" => Some(Self::Performance),
            "readability" => Some(Self::Readability),
            "security" => Some(Self::Security),
            _ => None,
        }
    }
}

/// Max Mode 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaxModeConfig {
    /// 并行尝试数量（best-of-N 中的 N）
    pub parallel_count: usize,
    /// 评分维度及其权重（维度 → 权重，权重之和应为 1.0）
    pub dimensions: HashMap<ScoreDimension, f64>,
    /// 最低综合得分阈值（低于此值的尝试会被标记为 low_quality）
    pub min_score_threshold: f64,
    /// 是否在结果中保留所有尝试（false 则只保留最佳）
    pub keep_all_attempts: bool,
    /// 每个尝试的最大 token 数（0 表示不限）
    pub max_tokens_per_attempt: usize,
    /// 使用的模型名称（可选，用于多模型对比）
    pub model_name: Option<String>,
    /// Judge 模型名称（可选，独立于尝试模型）
    pub judge_model: Option<String>,
}

impl Default for MaxModeConfig {
    fn default() -> Self {
        let mut dimensions = HashMap::new();
        dimensions.insert(
            ScoreDimension::Correctness,
            ScoreDimension::Correctness.default_weight(),
        );
        dimensions.insert(
            ScoreDimension::Completeness,
            ScoreDimension::Completeness.default_weight(),
        );
        dimensions.insert(
            ScoreDimension::CodeQuality,
            ScoreDimension::CodeQuality.default_weight(),
        );
        dimensions.insert(
            ScoreDimension::Performance,
            ScoreDimension::Performance.default_weight(),
        );
        dimensions.insert(
            ScoreDimension::Readability,
            ScoreDimension::Readability.default_weight(),
        );
        dimensions.insert(
            ScoreDimension::Security,
            ScoreDimension::Security.default_weight(),
        );
        Self {
            parallel_count: 3,
            dimensions,
            min_score_threshold: 0.5,
            keep_all_attempts: true,
            max_tokens_per_attempt: 0,
            model_name: None,
            judge_model: None,
        }
    }
}

impl MaxModeConfig {
    /// 创建快速配置（N=2，仅保留最佳）
    pub fn fast() -> Self {
        Self {
            parallel_count: 2,
            keep_all_attempts: false,
            ..Self::default()
        }
    }

    /// 创建深度配置（N=5，保留所有尝试）
    pub fn deep() -> Self {
        Self {
            parallel_count: 5,
            keep_all_attempts: true,
            min_score_threshold: 0.4,
            ..Self::default()
        }
    }

    /// 校验配置
    pub fn validate(&self) -> Result<(), String> {
        if self.parallel_count == 0 {
            return Err("parallel_count 不能为 0".into());
        }
        if self.parallel_count > 10 {
            return Err("parallel_count 不能超过 10（成本控制）".into());
        }
        if self.dimensions.is_empty() {
            return Err("至少需要一个评分维度".into());
        }
        let total: f64 = self.dimensions.values().sum();
        if (total - 1.0).abs() > 0.01 {
            return Err(format!("评分维度权重之和必须为 1.0，当前为 {:.3}", total));
        }
        if self.min_score_threshold < 0.0 || self.min_score_threshold > 1.0 {
            return Err("min_score_threshold 必须在 [0, 1] 范围内".into());
        }
        Ok(())
    }
}

/// 单个推理尝试
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningAttempt {
    /// 尝试 ID（0..N-1）
    pub id: usize,
    /// 尝试内容（推理结果）
    pub content: String,
    /// 各维度得分（0.0-1.0）
    pub scores: HashMap<ScoreDimension, f64>,
    /// 综合得分（加权平均）
    pub overall_score: f64,
    /// 评估反馈
    pub judge_feedback: String,
    /// 是否为低质量
    pub is_low_quality: bool,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 元数据（如 token 数、耗时等）
    pub metadata: HashMap<String, String>,
}

impl ReasoningAttempt {
    /// 创建一个未评分的尝试
    pub fn new(id: usize, content: impl Into<String>) -> Self {
        Self {
            id,
            content: content.into(),
            scores: HashMap::new(),
            overall_score: 0.0,
            judge_feedback: String::new(),
            is_low_quality: false,
            created_at: Utc::now(),
            metadata: HashMap::new(),
        }
    }

    /// 设置某维度得分
    pub fn set_score(&mut self, dimension: ScoreDimension, score: f64) {
        let clamped = score.clamp(0.0, 1.0);
        self.scores.insert(dimension, clamped);
    }

    /// 计算综合得分（根据配置的权重）
    pub fn compute_overall(&mut self, config: &MaxModeConfig) {
        let mut total = 0.0;
        for (dim, weight) in &config.dimensions {
            if let Some(score) = self.scores.get(dim) {
                total += score * weight;
            }
        }
        self.overall_score = total.clamp(0.0, 1.0);
        self.is_low_quality = self.overall_score < config.min_score_threshold;
    }

    /// 添加元数据
    pub fn with_metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }
}

/// Max Mode 执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaxModeResult {
    /// 最佳尝试
    pub best: ReasoningAttempt,
    /// 所有尝试（如果 keep_all_attempts 为 false，则只含 best）
    pub all_attempts: Vec<ReasoningAttempt>,
    /// 是否所有尝试都低于阈值
    pub all_low_quality: bool,
    /// 平均综合得分
    pub average_score: f64,
    /// 评分方差（衡量尝试间的差异）
    pub score_variance: f64,
    /// 总耗时（毫秒）
    pub total_elapsed_ms: u64,
}

impl MaxModeResult {
    /// 获取所有尝试的内容列表
    pub fn all_contents(&self) -> Vec<&str> {
        self.all_attempts
            .iter()
            .map(|a| a.content.as_str())
            .collect()
    }

    /// 获取备选方案（除最佳外的尝试，按得分降序）
    pub fn alternatives(&self) -> Vec<&ReasoningAttempt> {
        self.all_attempts
            .iter()
            .filter(|a| a.id != self.best.id)
            .collect::<Vec<_>>()
            .into_iter()
            .collect()
    }

    /// 转为 Markdown 报告
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# Max Mode 评估报告\n\n");
        md.push_str(&format!("- 并行尝试数：{}\n", self.all_attempts.len()));
        md.push_str(&format!("- 平均得分：{:.3}\n", self.average_score));
        md.push_str(&format!("- 得分方差：{:.4}\n", self.score_variance));
        md.push_str(&format!("- 总耗时：{} ms\n", self.total_elapsed_ms));
        if self.all_low_quality {
            md.push_str("- ⚠ 所有尝试均低于质量阈值\n");
        }
        md.push_str("\n## 最佳方案\n\n");
        md.push_str(&format!("- 尝试 ID：{}\n", self.best.id));
        md.push_str(&format!("- 综合得分：{:.3}\n", self.best.overall_score));
        if !self.best.judge_feedback.is_empty() {
            md.push_str(&format!("- 评审反馈：{}\n", self.best.judge_feedback));
        }
        md.push_str("\n### 各维度得分\n\n");
        let mut dims: Vec<_> = self.best.scores.iter().collect();
        dims.sort_by_key(|(d, _)| d.as_str());
        for (dim, score) in dims {
            md.push_str(&format!("- {}：{:.2}\n", dim.as_str(), score));
        }
        md.push_str("\n### 内容\n\n```\n");
        md.push_str(&self.best.content);
        md.push_str("\n```\n");

        if self.all_attempts.len() > 1 {
            md.push_str("\n## 其他尝试\n\n");
            for attempt in &self.all_attempts {
                if attempt.id == self.best.id {
                    continue;
                }
                md.push_str(&format!(
                    "### 尝试 #{}（得分 {:.3}）\n\n",
                    attempt.id, attempt.overall_score
                ));
                if !attempt.judge_feedback.is_empty() {
                    md.push_str(&format!("评审：{}\n\n", attempt.judge_feedback));
                }
                md.push_str("```\n");
                md.push_str(&attempt.content);
                md.push_str("\n```\n\n");
            }
        }
        md
    }
}

/// Judge 评估单个尝试的输入
#[derive(Debug, Clone)]
pub struct JudgeRequest<'a> {
    /// 原始问题
    pub question: &'a str,
    /// 尝试内容
    pub attempt_content: &'a str,
    /// 评分维度
    pub dimensions: &'a HashMap<ScoreDimension, f64>,
    /// 上下文（可选，如相关文件内容）
    pub context: Option<&'a str>,
}

/// Judge 评估结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgeVerdict {
    /// 各维度得分
    pub scores: HashMap<ScoreDimension, f64>,
    /// 反馈
    pub feedback: String,
}

impl JudgeVerdict {
    /// 从 JSON 解析（LLM Judge 响应）
    ///
    /// 期望格式：
    /// ```json
    /// {"scores": {"correctness": 0.9, "completeness": 0.8}, "feedback": "..."}
    /// ```
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// 转为 JSON
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

/// Max Mode 运行器
///
/// 注：本结构提供编排逻辑和评分聚合，实际 LLM 调用通过回调注入。
pub struct MaxModeRunner {
    config: MaxModeConfig,
}

impl MaxModeRunner {
    /// 创建运行器
    pub fn new(config: MaxModeConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config })
    }

    /// 使用默认配置创建
    // R14-DEEP-008: 不再使用 expect 导致 panic。若默认配置校验失败（未来
    // validate 规则变更），降级为跳过校验直接使用默认配置，并记录 error。
    pub fn with_default() -> Self {
        Self::new(MaxModeConfig::default()).unwrap_or_else(|e| {
            tracing::error!(
                "默认 MaxModeConfig 校验失败: {}，降级为跳过校验直接使用默认配置",
                e
            );
            Self {
                config: MaxModeConfig::default(),
            }
        })
    }

    /// 获取配置引用
    pub fn config(&self) -> &MaxModeConfig {
        &self.config
    }

    /// 构建 Judge 提示词
    pub fn build_judge_prompt(&self, req: &JudgeRequest<'_>) -> String {
        let mut prompt = String::new();
        prompt.push_str("你是一位严格的代码评审 Judge。请评估以下方案对给定问题的解答质量。\n\n");
        prompt.push_str(&format!("## 问题\n\n{}\n\n", req.question));
        if let Some(ctx) = req.context {
            prompt.push_str(&format!("## 上下文\n\n{}\n\n", ctx));
        }
        prompt.push_str(&format!("## 待评估方案\n\n{}\n\n", req.attempt_content));
        prompt.push_str("## 评分维度\n\n");
        let mut dims: Vec<_> = req.dimensions.iter().collect();
        dims.sort_by_key(|(d, _)| d.as_str());
        for (dim, weight) in dims {
            prompt.push_str(&format!(
                "- {}（权重 {:.2}）：0.0-1.0\n",
                dim.as_str(),
                weight
            ));
        }
        prompt.push_str("\n## 输出要求\n\n");
        prompt.push_str("请返回严格 JSON 格式：\n");
        prompt.push_str("```json\n");
        prompt.push_str("{\"scores\": {\"correctness\": 0.9, \"completeness\": 0.8, ...}, \"feedback\": \"简要反馈\"}\n");
        prompt.push_str("```\n");
        prompt
    }

    /// 评估所有尝试并选出最佳
    ///
    /// `judge_fn`：对每个尝试进行评估的回调。返回 (各维度得分, 反馈)。
    pub fn evaluate(
        &self,
        question: &str,
        attempts: Vec<String>,
        mut judge_fn: impl FnMut(&JudgeRequest<'_>) -> JudgeVerdict,
    ) -> MaxModeResult {
        let start = std::time::Instant::now();
        let n = attempts.len();
        info!("Max Mode 开始评估 {} 个尝试", n);

        let mut scored: Vec<ReasoningAttempt> = Vec::with_capacity(n);
        for (id, content) in attempts.into_iter().enumerate() {
            let mut attempt = ReasoningAttempt::new(id, content);
            let req = JudgeRequest {
                question,
                attempt_content: &attempt.content,
                dimensions: &self.config.dimensions,
                context: None,
            };
            let verdict = judge_fn(&req);
            for (dim, score) in verdict.scores {
                attempt.set_score(dim, score);
            }
            attempt.judge_feedback = verdict.feedback;
            attempt.compute_overall(&self.config);
            info!("尝试 #{} 综合得分 {:.3}", id, attempt.overall_score);
            scored.push(attempt);
        }

        // R13-OMN-001 修复：attempts 为空时 scored 为空，下面 scored[best_idx]
        // 会越界 panic（best_idx 在 max_by 返回 None 时 fallback 为 0）。
        // 提前返回空的评估结果，避免崩溃。
        if scored.is_empty() {
            let best = ReasoningAttempt::new(0, String::new());
            return MaxModeResult {
                best: best.clone(),
                all_attempts: vec![best],
                all_low_quality: true,
                average_score: 0.0,
                score_variance: 0.0,
                total_elapsed_ms: start.elapsed().as_millis() as u64,
            };
        }

        // 选出最佳
        let best_idx = scored
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                a.overall_score
                    .partial_cmp(&b.overall_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);

        let all_low_quality = scored.iter().all(|a| a.is_low_quality);
        let average_score = if scored.is_empty() {
            0.0
        } else {
            scored.iter().map(|a| a.overall_score).sum::<f64>() / scored.len() as f64
        };
        let score_variance = if scored.len() <= 1 {
            0.0
        } else {
            let mean = average_score;
            let sum_sq: f64 = scored
                .iter()
                .map(|a| (a.overall_score - mean).powi(2))
                .sum();
            sum_sq / scored.len() as f64
        };

        let best = scored[best_idx].clone();
        let all_attempts = if self.config.keep_all_attempts {
            scored
        } else {
            vec![best.clone()]
        };

        let total_elapsed_ms = start.elapsed().as_millis() as u64;
        info!(
            "Max Mode 完成：最佳 #{} 得分 {:.3}，平均 {:.3}，方差 {:.4}",
            best.id, best.overall_score, average_score, score_variance
        );

        MaxModeResult {
            best,
            all_attempts,
            all_low_quality,
            average_score,
            score_variance,
            total_elapsed_ms,
        }
    }

    /// 使用规则评分（无 LLM）
    ///
    /// 适用于自动化测试或简单场景。R10-DEEP-013: 重写各维度评分逻辑，避免
    /// 原实现"内容长度 > 50 → correctness=0.8"等与维度语义严重不符的简陋判断。
    ///
    /// 新规则结合多特征加权，更合理地反映各维度语义：
    /// - **correctness**：内容非空 + 与问题关键词重合度 + 无显式错误标记（TODO/FIXME/panic!/unimplemented!）
    /// - **completeness**：内容长度阶梯 + 是否包含代码块 + 是否包含解释性文本
    /// - **code_quality**：代码特征（函数定义/类型注解/错误处理/测试）综合
    /// - **performance**：是否避免已知低效模式（嵌套循环/O(n²) 嫌疑/无界集合）
    /// - **readability**：平均行长 + 注释密度 + 空行比例
    /// - **security**：是否包含危险 API（eval/exec/system/sql 拼接/硬编码密钥）
    pub fn evaluate_with_rules(&self, question: &str, attempts: Vec<String>) -> MaxModeResult {
        self.evaluate(question, attempts, |req| {
            let content = req.attempt_content;
            let question_lower = req.question.to_lowercase();
            let mut scores = HashMap::new();

            // R10-DEEP-013: correctness 综合特征=(1)内容非空 (2)与问题关键词重合度 (3)无显式错误标记
            let correctness = {
                if content.is_empty() {
                    0.1
                } else {
                    let mut score: f64 = 0.3; // 非空基础分
                    // 关键词重合度：从问题中抽取长度>=3的单词，计算在答案中出现的比例
                    let q_words: Vec<&str> = question_lower
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|s| s.len() >= 3)
                        .collect();
                    if !q_words.is_empty() {
                        let content_lower = content.to_lowercase();
                        let hit = q_words.iter().filter(|w| content_lower.contains(*w)).count();
                        let ratio = hit as f64 / q_words.len() as f64;
                        score += ratio * 0.4;
                    } else {
                        score += 0.2;
                    }
                    // 显式错误/未完成标记扣分
                    let bad_markers = ["todo!", "fixme", "panic!", "unimplemented!", "todo:", "fix me"];
                    let bad_count = bad_markers.iter().filter(|m| content.to_lowercase().contains(*m)).count();
                    score -= bad_count as f64 * 0.15;
                    score.clamp(0.0, 1.0)
                }
            };
            scores.insert(ScoreDimension::Correctness, correctness);

            // R10-DEEP-013: completeness 综合特征=(1)长度阶梯 (2)代码块 (3)解释性文本
            let completeness = {
                if content.is_empty() {
                    0.1
                } else {
                    let mut score: f64 = 0.0;
                    let char_count = content.chars().count();
                    if char_count >= 500 {
                        score += 0.4;
                    } else if char_count >= 200 {
                        score += 0.3;
                    } else if char_count >= 80 {
                        score += 0.2;
                    } else {
                        score += 0.1;
                    }
                    if content.contains("```") {
                        score += 0.3;
                    }
                    let has_explanation = content.contains('，') || content.contains('。')
                        || content.to_lowercase().contains("because")
                        || content.to_lowercase().contains("therefore")
                        || content.contains("由于") || content.contains("因此") || content.contains("因为");
                    if has_explanation {
                        score += 0.3;
                    }
                    score.clamp(0.0, 1.0)
                }
            };
            scores.insert(ScoreDimension::Completeness, completeness);

            // R10-DEEP-013: code_quality 综合特征=函数定义/类型注解/错误处理/测试
            let code_quality = {
                if content.is_empty() {
                    0.1
                } else {
                    let has_func = content.contains("fn ") || content.contains("def ")
                        || content.contains("function ") || content.contains("func ");
                    let has_type = content.contains(": i32") || content.contains(": i64")
                        || content.contains(": String") || content.contains(": bool")
                        || content.contains(": str") || content.contains("-> ")
                        || content.contains(": int") || content.contains(": str")
                        || content.contains(": bool") || content.contains(": float");
                    let has_error_handling = content.contains("Result<") || content.contains("Option<")
                        || content.contains("try") || content.contains("catch")
                        || content.contains("?") || content.contains("unwrap_or")
                        || content.contains("expect(") || content.contains("if err");
                    let has_test = content.contains("#[test]") || content.contains("#[cfg(test)]")
                        || content.contains("test_") || content.contains("def test")
                        || content.contains("it(") || content.contains("describe(");

                    let mut score: f64 = 0.2; // 基础分
                    if has_func { score += 0.25; }
                    if has_type { score += 0.2; }
                    if has_error_handling { score += 0.25; }
                    if has_test { score += 0.1; }
                    score.clamp(0.0, 1.0)
                }
            };
            scores.insert(ScoreDimension::CodeQuality, code_quality);

            // R10-DEEP-013: performance 检测已知低效模式=嵌套循环/O(n²)/无界集合增长
            let performance = {
                if content.is_empty() {
                    0.5
                } else {
                    let mut score: f64 = 0.8; // 默认良好
                    let content_low = content.to_lowercase();
                    // 检测：出现 "for " 后 5 行内再出现 "for "/"while " 视为嵌套循环嫌疑
                    if content_low.matches("for ").count() >= 2 || content_low.matches("while ").count() >= 2 {
                        let lines: Vec<&str> = content.lines().collect();
                        let mut nested = false;
                        for i in 0..lines.len().saturating_sub(1) {
                            let low = lines[i].to_lowercase();
                            if low.contains("for ") || low.contains("while ") {
                                for low2 in lines
                                    .iter()
                                    .take(lines.len().min(i + 6))
                                    .skip(i + 1)
                                    .map(|l| l.to_lowercase())
                                {
                                    if low2.contains("for ") || low2.contains("while ") {
                                        nested = true;
                                        break;
                                    }
                                }
                            }
                            if nested { break; }
                        }
                        if nested {
                            score -= 0.3;
                        }
                    }
                    // 显式 O(n²) 字样
                    if content.contains("O(n²)") || content.contains("O(n^2)")
                        || content.contains("O(N²)") || content.contains("O(N^2)") {
                        score -= 0.2;
                    }
                    // 无界集合增长（Vec::new() 后在循环中 push 且无容量预估）
                    if content.contains("Vec::new()") && content.contains("push(") {
                        score -= 0.1;
                    }
                    score.clamp(0.0, 1.0)
                }
            };
            scores.insert(ScoreDimension::Performance, performance);

            // R10-DEEP-013: readability 综合特征=平均行长+注释密度+空行比例
            let readability = {
                if content.is_empty() {
                    0.5
                } else {
                    let lines: Vec<&str> = content.lines().collect();
                    let non_empty: Vec<&str> = lines.iter().copied().filter(|l| !l.trim().is_empty()).collect();
                    let avg_line_len = if non_empty.is_empty() {
                        0.0
                    } else {
                        let total: usize = non_empty.iter().map(|l| l.chars().count()).sum();
                        total as f64 / non_empty.len() as f64
                    };
                    // 平均行长评分：理想区间 [30, 80]
                    let len_score: f64 = if (30.0..=80.0).contains(&avg_line_len) {
                        0.4
                    } else if avg_line_len < 30.0 {
                        0.3
                    } else if avg_line_len <= 120.0 {
                        0.25
                    } else {
                        0.1
                    };
                    // 注释密度：注释行占比（理想 5%-25%）
                    let comment_lines = non_empty.iter()
                        .filter(|l| l.trim_start().starts_with("//") || l.trim_start().starts_with('#') || l.trim_start().starts_with("///"))
                        .count();
                    let comment_ratio = comment_lines as f64 / non_empty.len() as f64;
                    let comment_score = if (0.05..=0.25).contains(&comment_ratio) {
                        0.3
                    } else if comment_ratio > 0.25 && comment_ratio <= 0.5 {
                        0.2
                    } else if comment_ratio > 0.0 {
                        0.15
                    } else {
                        0.1
                    };
                    // 空行比例：合理分段（理想 5%-30%）
                    let blank = lines.len() - non_empty.len();
                    let blank_ratio = if lines.is_empty() { 0.0 } else { blank as f64 / lines.len() as f64 };
                    let blank_score = if (0.05..=0.3).contains(&blank_ratio) {
                        0.3
                    } else if blank_ratio > 0.3 {
                        0.15
                    } else {
                        0.1
                    };
                    (len_score + comment_score + blank_score).clamp(0.0_f64, 1.0_f64)
                }
            };
            scores.insert(ScoreDimension::Readability, readability);

            // R10-DEEP-013: security 检测危险 API=eval/exec/system/sql 拼接/硬编码密钥
            let security = {
                if content.is_empty() {
                    0.5
                } else {
                    let content_low = content.to_lowercase();
                    let mut score: f64 = 0.9;
                    let danger_signals = [
                        "eval(", "exec(", "system(", "popen(",
                        "os.system", "subprocess.call(\"", "subprocess.run(shell=true",
                        "innerhtml", "dangerouslysetinnerhtml",
                    ];
                    let mut danger_count = 0;
                    for s in &danger_signals {
                        if content_low.contains(s) {
                            danger_count += 1;
                        }
                    }
                    // SQL 拼接嫌疑（字符串拼接 + sql 关键字）
                    if (content_low.contains("select ") || content_low.contains("insert into") || content_low.contains("update "))
                        && (content.contains("+") || content.contains("format!") || content.contains("{}")) {
                        danger_count += 1;
                    }
                    // 硬编码密钥嫌疑
                    if content_low.contains("api_key = \"") || content_low.contains("password = \"")
                        || content_low.contains("secret = \"") || content_low.contains("token = \"") {
                        danger_count += 1;
                    }
                    score -= danger_count as f64 * 0.2;
                    score.clamp(0.0, 1.0)
                }
            };
            scores.insert(ScoreDimension::Security, security);

            let feedback = format!(
                "规则评分：correctness={:.2}, completeness={:.2}, code_quality={:.2}, performance={:.2}, readability={:.2}, security={:.2}",
                correctness, completeness, code_quality, performance, readability, security
            );

            JudgeVerdict { scores, feedback }
        })
    }
}

/// 解析 Judge 的 JSON 响应
///
/// 容错处理：移除可能的 markdown 代码块标记
pub fn parse_judge_response(raw: &str) -> Result<JudgeVerdict, String> {
    let trimmed = raw.trim();
    // 移除 ```json ... ``` 包装
    let json_str = if trimmed.starts_with("```") {
        let inner = trimmed
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim();
        inner
    } else {
        trimmed
    };
    JudgeVerdict::from_json(json_str).map_err(|e| {
        warn!("解析 Judge 响应失败: {}", e);
        format!("解析 Judge 响应失败: {}", e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_score_dimension_default_weights_sum_to_one() {
        let dims = [
            ScoreDimension::Correctness,
            ScoreDimension::Completeness,
            ScoreDimension::CodeQuality,
            ScoreDimension::Performance,
            ScoreDimension::Readability,
            ScoreDimension::Security,
        ];
        let total: f64 = dims.iter().map(|d| d.default_weight()).sum();
        assert!(
            (total - 1.0).abs() < 0.001,
            "权重之和应为 1.0，实际 {:.4}",
            total
        );
    }

    #[test]
    fn test_score_dimension_roundtrip() {
        let dims = [
            ScoreDimension::Correctness,
            ScoreDimension::Completeness,
            ScoreDimension::CodeQuality,
            ScoreDimension::Performance,
            ScoreDimension::Readability,
            ScoreDimension::Security,
        ];
        for d in &dims {
            assert_eq!(ScoreDimension::parse_str(d.as_str()), Some(*d));
        }
        assert_eq!(ScoreDimension::parse_str("unknown"), None);
    }

    #[test]
    fn test_config_default_validates() {
        let config = MaxModeConfig::default();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_config_zero_parallel_fails() {
        let config = MaxModeConfig {
            parallel_count: 0,
            ..MaxModeConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_config_too_many_parallel_fails() {
        let config = MaxModeConfig {
            parallel_count: 11,
            ..MaxModeConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_config_bad_weights_fails() {
        let mut config = MaxModeConfig::default();
        config.dimensions.clear();
        config.dimensions.insert(ScoreDimension::Correctness, 0.5);
        // 只有一个 0.5 权重，总和不等于 1
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_config_fast_and_deep_presets() {
        assert!(MaxModeConfig::fast().validate().is_ok());
        assert!(MaxModeConfig::deep().validate().is_ok());
        assert_eq!(MaxModeConfig::fast().parallel_count, 2);
        assert_eq!(MaxModeConfig::deep().parallel_count, 5);
    }

    #[test]
    fn test_config_bad_threshold_fails() {
        let config = MaxModeConfig {
            min_score_threshold: 1.5,
            ..MaxModeConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_reasoning_attempt_new() {
        let attempt = ReasoningAttempt::new(0, "测试内容");
        assert_eq!(attempt.id, 0);
        assert_eq!(attempt.content, "测试内容");
        assert_eq!(attempt.overall_score, 0.0);
        assert!(!attempt.is_low_quality);
    }

    #[test]
    fn test_attempt_set_score_clamps() {
        let mut attempt = ReasoningAttempt::new(0, "");
        attempt.set_score(ScoreDimension::Correctness, 1.5);
        assert_eq!(attempt.scores.get(&ScoreDimension::Correctness), Some(&1.0));
        attempt.set_score(ScoreDimension::Completeness, -0.5);
        assert_eq!(
            attempt.scores.get(&ScoreDimension::Completeness),
            Some(&0.0)
        );
    }

    #[test]
    fn test_attempt_compute_overall() {
        let config = MaxModeConfig::default();
        let mut attempt = ReasoningAttempt::new(0, "");
        attempt.set_score(ScoreDimension::Correctness, 0.8);
        attempt.set_score(ScoreDimension::Completeness, 0.6);
        attempt.set_score(ScoreDimension::CodeQuality, 0.7);
        attempt.set_score(ScoreDimension::Performance, 0.5);
        attempt.set_score(ScoreDimension::Readability, 0.9);
        attempt.set_score(ScoreDimension::Security, 1.0);
        attempt.compute_overall(&config);
        // 加权平均
        let expected = 0.8 * 0.35 + 0.6 * 0.20 + 0.7 * 0.15 + 0.5 * 0.10 + 0.9 * 0.10 + 1.0 * 0.10;
        assert!((attempt.overall_score - expected).abs() < 0.001);
        assert!(!attempt.is_low_quality);
    }

    #[test]
    fn test_attempt_low_quality_detection() {
        let config = MaxModeConfig {
            min_score_threshold: 0.9,
            ..MaxModeConfig::default()
        };
        let mut attempt = ReasoningAttempt::new(0, "");
        attempt.set_score(ScoreDimension::Correctness, 0.5);
        attempt.compute_overall(&config);
        assert!(attempt.is_low_quality);
    }

    #[test]
    fn test_attempt_with_metadata() {
        let attempt = ReasoningAttempt::new(0, "")
            .with_metadata("tokens", "1234")
            .with_metadata("elapsed_ms", "567");
        assert_eq!(attempt.metadata.get("tokens"), Some(&"1234".to_string()));
        assert_eq!(attempt.metadata.get("elapsed_ms"), Some(&"567".to_string()));
    }

    #[test]
    fn test_judge_verdict_json_roundtrip() {
        let mut scores = HashMap::new();
        scores.insert(ScoreDimension::Correctness, 0.85);
        scores.insert(ScoreDimension::Completeness, 0.70);
        let verdict = JudgeVerdict {
            scores,
            feedback: "整体良好".into(),
        };
        let json = verdict.to_json();
        let parsed = JudgeVerdict::from_json(&json).expect("解析失败");
        assert_eq!(parsed.scores.get(&ScoreDimension::Correctness), Some(&0.85));
        assert_eq!(parsed.feedback, "整体良好");
    }

    #[test]
    fn test_parse_judge_response_with_markdown_wrapper() {
        let raw = "```json\n{\"scores\": {\"correctness\": 0.9}, \"feedback\": \"ok\"}\n```";
        let verdict = parse_judge_response(raw).expect("解析失败");
        assert_eq!(verdict.scores.get(&ScoreDimension::Correctness), Some(&0.9));
    }

    #[test]
    fn test_parse_judge_response_plain_json() {
        let raw = "{\"scores\": {\"correctness\": 0.5}, \"feedback\": \"\"}";
        let verdict = parse_judge_response(raw).expect("解析失败");
        assert_eq!(verdict.scores.get(&ScoreDimension::Correctness), Some(&0.5));
    }

    #[test]
    fn test_parse_judge_response_invalid() {
        let raw = "not a json";
        assert!(parse_judge_response(raw).is_err());
    }

    #[test]
    fn test_build_judge_prompt_contains_question() {
        let runner = MaxModeRunner::with_default();
        let req = JudgeRequest {
            question: "如何修复 null pointer？",
            attempt_content: "使用 if let Some(x) 处理",
            dimensions: &runner.config().dimensions,
            context: None,
        };
        let prompt = runner.build_judge_prompt(&req);
        assert!(prompt.contains("如何修复 null pointer？"));
        assert!(prompt.contains("使用 if let Some(x) 处理"));
        assert!(prompt.contains("correctness"));
    }

    #[test]
    fn test_evaluate_with_rules_picks_best() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec![
            "短".to_string(),
            "这是一个完整的回答，包含代码示例：\n```rust\nfn main() {}\n```".to_string(),
            "中等长度的回答".to_string(),
        ];
        let result = runner.evaluate_with_rules("问题", attempts);
        assert_eq!(result.all_attempts.len(), 3);
        assert_eq!(result.best.id, 1);
        assert!(result.best.overall_score > result.all_attempts[0].overall_score);
    }

    #[test]
    fn test_evaluate_keep_all_false() {
        let config = MaxModeConfig {
            keep_all_attempts: false,
            ..MaxModeConfig::default()
        };
        let runner = MaxModeRunner::new(config).unwrap();
        let attempts = vec!["短".to_string(), "较长的回答内容，超过 50 字符".to_string()];
        let result = runner.evaluate_with_rules("问题", attempts);
        assert_eq!(result.all_attempts.len(), 1);
        assert_eq!(result.all_attempts[0].id, result.best.id);
    }

    #[test]
    fn test_evaluate_all_low_quality() {
        let config = MaxModeConfig {
            min_score_threshold: 0.99,
            ..MaxModeConfig::default()
        };
        let runner = MaxModeRunner::new(config).unwrap();
        let attempts = vec!["短".to_string(), "另一短回答".to_string()];
        let result = runner.evaluate_with_rules("问题", attempts);
        assert!(result.all_low_quality);
    }

    #[test]
    fn test_evaluate_score_variance_single_attempt() {
        let runner = MaxModeRunner::with_default();
        let result = runner.evaluate_with_rules("问题", vec!["单个尝试".to_string()]);
        assert_eq!(result.score_variance, 0.0);
    }

    #[test]
    fn test_evaluate_average_score() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec!["短".to_string(), "较长的回答内容，超过 50 字符".to_string()];
        let result = runner.evaluate_with_rules("问题", attempts);
        let expected_avg =
            (result.all_attempts[0].overall_score + result.all_attempts[1].overall_score) / 2.0;
        assert!((result.average_score - expected_avg).abs() < 0.001);
    }

    #[test]
    fn test_result_markdown_contains_best() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec!["短".to_string(), "完整回答".to_string()];
        let result = runner.evaluate_with_rules("问题", attempts);
        let md = result.to_markdown();
        assert!(md.contains("# Max Mode 评估报告"));
        assert!(md.contains("最佳方案"));
        assert!(md.contains("各维度得分"));
    }

    #[test]
    fn test_result_alternatives() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec![
            "短".to_string(),
            "完整回答".to_string(),
            "中等回答".to_string(),
        ];
        let result = runner.evaluate_with_rules("问题", attempts);
        let alts = result.alternatives();
        assert_eq!(alts.len(), 2);
        for alt in alts {
            assert_ne!(alt.id, result.best.id);
        }
    }

    #[test]
    fn test_result_all_contents() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec!["A".to_string(), "B".to_string()];
        let result = runner.evaluate_with_rules("问题", attempts);
        let contents = result.all_contents();
        assert_eq!(contents.len(), 2);
    }

    #[test]
    fn test_runner_new_invalid_config() {
        let config = MaxModeConfig {
            parallel_count: 0,
            ..MaxModeConfig::default()
        };
        assert!(MaxModeRunner::new(config).is_err());
    }

    #[test]
    fn test_evaluate_custom_judge_fn() {
        let runner = MaxModeRunner::with_default();
        let attempts = vec!["尝试1".to_string(), "尝试2".to_string()];
        let result = runner.evaluate("问题", attempts, |req| {
            let mut scores = HashMap::new();
            // 第二个尝试得分更高
            let base = if req.attempt_content == "尝试2" {
                0.9
            } else {
                0.3
            };
            for d in [
                ScoreDimension::Correctness,
                ScoreDimension::Completeness,
                ScoreDimension::CodeQuality,
                ScoreDimension::Performance,
                ScoreDimension::Readability,
                ScoreDimension::Security,
            ] {
                scores.insert(d, base);
            }
            JudgeVerdict {
                scores,
                feedback: "测试反馈".into(),
            }
        });
        assert_eq!(result.best.id, 1);
        assert!((result.best.overall_score - 0.9).abs() < 0.001);
        assert_eq!(result.best.judge_feedback, "测试反馈");
    }
}
