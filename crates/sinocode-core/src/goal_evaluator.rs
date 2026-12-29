// =============================================================================
// SinoCode Core - Goal/Stop Condition（目标停止条件评估）
// =============================================================================
// Goal/Stop Condition 设计：
// 1. 用户或 Agent 设置一个明确的停止目标（如"实现登录功能并通过测试"）
// 2. 每次 Agent 迭代后，评估当前状态是否满足停止条件
// 3. 评估方式：
//    a) 规则评估：检查预定义的条件（测试通过、文件存在、无错误等）
//    b) LLM Judge 评估：构建 judge prompt，由独立模型调用评估
// 4. 评估结果决定 Agent Loop 是否继续迭代
// =============================================================================

use crate::error::CoreResult;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::{debug, info};

/// 目标类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalType {
    /// 任务完成型：完成特定开发任务
    TaskCompletion,
    /// 测试通过型：所有测试通过
    TestPass,
    /// 文件存在型：特定文件存在
    FileExistence,
    /// 自定义条件型：用户自定义的停止条件
    Custom,
}

/// 目标相位（对标 DSH goal phase 生命周期）。
///
/// `completed: bool` 只能表达「完成与否」；相位补充「暂停」「受阻」两种
/// durable 状态：暂停/受阻的目标不驱动自动续轮，Goal Gate 收尾仲裁对其放行
/// （用户/模型显式声明的暂停或受阻，继续强制推进反而违背意图）。
/// 旧快照没有该字段，serde default = Active，语义与旧行为完全一致。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalPhase {
    /// 进行中（默认；与旧版无相位时的行为一致）
    #[default]
    Active,
    /// 已暂停（宿主 pause / 模型在 direct-human 轮 pause；不驱动续轮）
    Paused,
    /// 受阻（模型声明无法推进 / 续轮达到上限；携带 blocked_reason）
    Blocked,
    /// 已完成（与 completed=true 同步置位）
    Complete,
}

impl GoalPhase {
    /// 是否为终态（完成或受阻）：终态目标不再驱动自动续轮。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Blocked)
    }

    /// serde default 判等辅助（skip_serializing_if 用，保旧快照字节形状）。
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active)
    }
}

/// 受阻原因（对标 DSH blockedReason{code,message}）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalBlockedReason {
    /// 机器可读的原因码（如 round-limit / model-declared）
    pub code: String,
    /// 人类可读的说明
    pub message: String,
}

/// revision 的 serde default（旧快照无此字段时视为初版）。
fn default_goal_revision() -> u64 {
    1
}

/// revision==1 时不序列化（保旧快照字节形状）。
fn revision_is_initial(value: &u64) -> bool {
    *value <= 1
}

/// rounds_started==0 时不序列化（保旧快照字节形状）。
fn is_zero_rounds(value: &usize) -> bool {
    *value == 0
}

/// 停止条件评估结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalEvaluationResult {
    /// 是否满足停止条件
    pub satisfied: bool,
    /// 满足的条件数
    pub criteria_met: usize,
    /// 总条件数
    pub criteria_total: usize,
    /// 各条件的评估详情
    pub details: Vec<CriterionEvaluation>,
    /// 评估摘要（供日志和调试）
    pub summary: String,
    /// 置信度（0.0 - 1.0）
    pub confidence: f64,
}

/// 单个条件的评估
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriterionEvaluation {
    /// 条件描述
    pub description: String,
    /// 是否满足
    pub met: bool,
    /// 评估证据（为什么满足/不满足）
    pub evidence: String,
}

/// 验收判据：由宿主显式声明、在模型即将收尾时确定性执行。
///
/// 与 `success_criteria`（自然语言，交给 LLM judge）不同，这里的每一项都能被
/// 程序直接判定：命令的退出码、文件是否存在/包含指定片段。Goal Gate 在启发式
/// 判定 `Completed` 之后、LLM judge 之前执行它，因此「未通过验收却宣布完成」
/// 会被确定性拦下，不依赖 judge 是否被配置或是否愿意配合。
///
/// **不进入模型可见工具 schema**：`create_goal` 的参数是模型可写的，把验收
/// 塞进去会推高 always-on / 工具描述 token 预算。权威供给方是宿主 API
/// （AgentLoop 的运行时 setter）、`GoalCondition.acceptance` 与
/// `EvalCase.acceptance`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceSpec {
    /// 必须成功执行的验收命令（退出码 0 才算通过）
    #[serde(default)]
    pub commands: Vec<String>,
    /// 必须满足的文件断言（相对 project_root）
    #[serde(default)]
    pub files: Vec<AcceptanceFile>,
}

impl AcceptanceSpec {
    /// 是否没有任何可执行判据（空规格等价于不启用验收）。
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.files.is_empty()
    }
}

/// 单条文件验收断言（相对 `project_root`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceFile {
    /// 相对项目根目录的路径
    pub path: String,
    /// 期望存在性（None 表示不检查）
    #[serde(default)]
    pub exists: Option<bool>,
    /// 期望文件内容包含该子串（None 表示不检查）
    #[serde(default)]
    pub content_contains: Option<String>,
}

/// 目标停止条件定义
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalCondition {
    /// 目标 ID
    pub id: String,
    /// 目标类型
    pub goal_type: GoalType,
    /// 目标描述（自然语言）
    pub description: String,
    /// 成功条件列表（每个条件需要满足）
    pub success_criteria: Vec<String>,
    /// 最大迭代次数（超过则强制停止）
    pub max_iterations: usize,
    /// 已评估次数
    pub evaluation_count: usize,
    /// 是否已完成
    pub completed: bool,
    /// 可选的确定性验收判据。
    ///
    /// 只作为**宿主传参通道**：`set_goal_condition` 会把它搬运到 AgentLoop 的
    /// 运行时字段。它**不随 `create_goal` 历史恢复**——`restore_goal_condition_from_history`
    /// 只能从模型工具参数重建目标，而验收刻意不进入模型可见 schema。
    #[serde(default)]
    pub acceptance: Option<AcceptanceSpec>,
    /// 目标相位（默认 Active；旧快照缺省即 Active，行为不变）。
    #[serde(default, skip_serializing_if = "GoalPhase::is_active")]
    pub phase: GoalPhase,
    /// 受阻原因（仅 phase=Blocked 时有值）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<GoalBlockedReason>,
    /// 目标版本号（乐观并发控制）：每次 durable 变更 +1。
    /// 模型 update_goal 携带 revision 时强校验，防陈旧轮次静默覆盖新目标。
    #[serde(
        default = "default_goal_revision",
        skip_serializing_if = "revision_is_initial"
    )]
    pub revision: u64,
    /// 已消耗的自动续轮数（goal-round driver 推进；跨引擎重建由快照回写携带）。
    #[serde(default, skip_serializing_if = "is_zero_rounds")]
    pub rounds_started: usize,
    /// 自动续轮上限（达到即 Blocked(round-limit)，对标 DSH maxGoalRounds）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_goal_rounds: Option<usize>,
    /// 是否允许空闲自动续轮。**默认 false**：模型 create_goal 不开启
    /// （防模型自建目标后无限自转）；仅宿主 `/goal set`/`resume` 显式开启。
    /// 这是比 DSH armed 语义更保守的有意差异。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_continue: bool,
}

impl GoalCondition {
    /// 创建一个新的任务完成型目标
    pub fn task_completion(description: impl Into<String>, criteria: Vec<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            goal_type: GoalType::TaskCompletion,
            description: description.into(),
            success_criteria: criteria,
            max_iterations: 50,
            evaluation_count: 0,
            completed: false,
            acceptance: None,
            phase: GoalPhase::Active,
            blocked_reason: None,
            revision: 1,
            rounds_started: 0,
            max_goal_rounds: None,
            auto_continue: false,
        }
    }

    /// 创建一个测试通过型目标
    pub fn test_pass(description: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            goal_type: GoalType::TestPass,
            description: description.into(),
            success_criteria: vec![
                "所有单元测试通过".to_string(),
                "没有编译错误".to_string(),
                "代码覆盖率不低于基线".to_string(),
            ],
            max_iterations: 30,
            evaluation_count: 0,
            completed: false,
            acceptance: None,
            phase: GoalPhase::Active,
            blocked_reason: None,
            revision: 1,
            rounds_started: 0,
            max_goal_rounds: None,
            auto_continue: false,
        }
    }

    /// 创建一个文件存在型目标
    pub fn file_existence(description: impl Into<String>, files: Vec<String>) -> Self {
        let criteria: Vec<String> = files.iter().map(|f| format!("文件 {} 存在", f)).collect();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            goal_type: GoalType::FileExistence,
            description: description.into(),
            success_criteria: criteria,
            max_iterations: 20,
            evaluation_count: 0,
            completed: false,
            acceptance: None,
            phase: GoalPhase::Active,
            blocked_reason: None,
            revision: 1,
            rounds_started: 0,
            max_goal_rounds: None,
            auto_continue: false,
        }
    }

    /// 创建一个自定义目标
    pub fn custom(description: impl Into<String>, criteria: Vec<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            goal_type: GoalType::Custom,
            description: description.into(),
            success_criteria: criteria,
            max_iterations: 50,
            evaluation_count: 0,
            completed: false,
            acceptance: None,
            phase: GoalPhase::Active,
            blocked_reason: None,
            revision: 1,
            rounds_started: 0,
            max_goal_rounds: None,
            auto_continue: false,
        }
    }

    /// 设置最大迭代次数
    pub fn with_max_iterations(mut self, max: usize) -> Self {
        self.max_iterations = max;
        self
    }

    /// 相位感知的「已完成」判定：completed 布尔或 Complete 相位皆算。
    pub fn is_finished(&self) -> bool {
        self.completed || self.phase == GoalPhase::Complete
    }

    /// 是否处于暂停/受阻（这两种相位不驱动续轮，Goal Gate 收尾放行）。
    pub fn is_paused_or_blocked(&self) -> bool {
        matches!(self.phase, GoalPhase::Paused | GoalPhase::Blocked)
    }
}

/// 评估证据（提供给评估器的上下文信息）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvaluationEvidence {
    /// 最近一次工具调用的结果摘要
    pub last_tool_result: Option<String>,
    /// 最近迭代的输出摘要
    pub last_iteration_output: Option<String>,
    /// 已修改的文件列表
    pub modified_files: Vec<String>,
    /// 测试结果（如果有）
    pub test_result: Option<TestResultSummary>,
    /// 编译状态
    pub compilation_status: Option<CompilationStatus>,
    /// 自定义证据键值对
    pub custom_evidence: HashMap<String, String>,
}

/// 测试结果摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResultSummary {
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub total: usize,
}

impl TestResultSummary {
    /// 是否全部通过
    pub fn all_passed(&self) -> bool {
        self.failed == 0 && self.passed > 0
    }

    /// 通过率
    pub fn pass_rate(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        self.passed as f64 / self.total as f64
    }
}

/// 编译状态
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompilationStatus {
    pub success: bool,
    pub error_count: usize,
    pub warning_count: usize,
}

/// 目标评估器
///
/// 基于规则评估停止条件是否满足。
/// 对于需要 LLM 判断的复杂条件，提供 `build_judge_prompt` 方法生成 judge prompt。
pub struct GoalEvaluator {
    /// 当前目标（可为空，表示无目标）
    goal: Option<GoalCondition>,
}

impl GoalEvaluator {
    /// 创建一个没有目标的评估器
    pub fn new() -> Self {
        Self { goal: None }
    }

    /// 设置目标
    pub fn set_goal(&mut self, goal: GoalCondition) {
        info!(
            "设置停止目标: {} (类型: {:?})",
            goal.description, goal.goal_type
        );
        self.goal = Some(goal);
    }

    /// 清除目标
    pub fn clear_goal(&mut self) {
        self.goal = None;
    }

    /// 获取当前目标
    pub fn goal(&self) -> Option<&GoalCondition> {
        self.goal.as_ref()
    }

    /// 是否有目标
    pub fn has_goal(&self) -> bool {
        self.goal.is_some()
    }

    /// 评估当前状态是否满足停止条件
    ///
    /// 基于提供的证据评估每个成功条件。
    /// 对于规则可以判断的条件直接判断；对于需要 LLM 的条件标记为"需要 LLM 评估"。
    pub fn evaluate(
        &mut self,
        evidence: &EvaluationEvidence,
        current_iteration: usize,
    ) -> CoreResult<GoalEvaluationResult> {
        let Some(goal) = self.goal.as_mut() else {
            return Ok(GoalEvaluationResult {
                satisfied: false,
                criteria_met: 0,
                criteria_total: 0,
                details: vec![],
                summary: "未设置停止目标".to_string(),
                confidence: 0.0,
            });
        };

        goal.evaluation_count += 1;

        // 记录本轮是否已达最大迭代次数。R12-GOAL-001 修复：原实现在这里直接
        // 返回 satisfied=true + confidence=1.0，把"因停止条件而强制中断"误报为
        // "已成功达成目标"，误导上层按成功终止循环。现在仍照常评估各条件，
        // satisfied/confidence 反映真实达标情况；满迭代仅在结束阶段强制置 completed
        // 以便循环安全停止，但不再伪造成功结论。
        let at_max_iterations = current_iteration >= goal.max_iterations;

        // 评估每个条件
        let mut details = Vec::new();
        let mut met_count = 0;

        for criterion in &goal.success_criteria {
            let evaluation = Self::evaluate_criterion(criterion, evidence);
            if evaluation.met {
                met_count += 1;
            }
            details.push(evaluation);
        }

        let total = goal.success_criteria.len();
        let satisfied = met_count == total && total > 0;
        let confidence = if total > 0 {
            met_count as f64 / total as f64
        } else {
            0.0
        };

        if satisfied || at_max_iterations {
            goal.completed = true;
            goal.phase = GoalPhase::Complete;
        }

        let mut summary = format!(
            "目标「{}」: {}/{} 条件满足{}",
            goal.description,
            met_count,
            total,
            if satisfied { "（已达成）" } else { "" }
        );
        // 满迭代但未达成：在总结中如实标注强制停止，避免与"真实成功"混淆。
        if at_max_iterations && !satisfied {
            goal.completed = true;
            summary.push_str(&format!(
                "（已达最大迭代次数 {}，强制停止且未确认达成）",
                goal.max_iterations
            ));
        }

        debug!("目标评估: {}", summary);

        Ok(GoalEvaluationResult {
            satisfied,
            criteria_met: met_count,
            criteria_total: total,
            details,
            summary,
            confidence,
        })
    }

    /// 评估单个条件
    fn evaluate_criterion(criterion: &str, evidence: &EvaluationEvidence) -> CriterionEvaluation {
        let lower = criterion.to_lowercase();

        // 规则 1：测试通过
        if lower.contains("测试") && lower.contains("通过") {
            if let Some(ref test) = evidence.test_result {
                let met = test.all_passed();
                return CriterionEvaluation {
                    description: criterion.to_string(),
                    met,
                    evidence: format!(
                        "测试结果: {} 通过, {} 失败, {} 忽略",
                        test.passed, test.failed, test.ignored
                    ),
                };
            }
            return CriterionEvaluation {
                description: criterion.to_string(),
                met: false,
                evidence: "未提供测试结果".to_string(),
            };
        }

        // 规则 2：编译成功/无错误
        if lower.contains("编译") || lower.contains("无错误") || lower.contains("没有错误")
        {
            if let Some(ref comp) = evidence.compilation_status {
                return CriterionEvaluation {
                    description: criterion.to_string(),
                    met: comp.success,
                    evidence: format!(
                        "编译状态: {} ({} 错误, {} 警告)",
                        if comp.success { "成功" } else { "失败" },
                        comp.error_count,
                        comp.warning_count
                    ),
                };
            }
            return CriterionEvaluation {
                description: criterion.to_string(),
                met: false,
                evidence: "未提供编译状态".to_string(),
            };
        }

        // 规则 3：文件存在
        if lower.contains("文件") && lower.contains("存在") {
            // 提取文件名（简单实现：查找引号或路径模式）
            for file in &evidence.modified_files {
                if criterion.contains(file) {
                    return CriterionEvaluation {
                        description: criterion.to_string(),
                        met: true,
                        evidence: format!("文件 {} 已在修改列表中", file),
                    };
                }
            }
            return CriterionEvaluation {
                description: criterion.to_string(),
                met: false,
                evidence: format!(
                    "修改的文件: {}",
                    if evidence.modified_files.is_empty() {
                        "无".to_string()
                    } else {
                        evidence.modified_files.join(", ")
                    }
                ),
            };
        }

        // 规则 4：代码覆盖率
        if lower.contains("覆盖率") {
            // 覆盖率需要外部工具提供，标记为需要 LLM 评估
            return CriterionEvaluation {
                description: criterion.to_string(),
                met: false,
                evidence: "覆盖率条件需要 LLM Judge 评估或外部工具数据".to_string(),
            };
        }

        // 默认：需要 LLM 评估
        CriterionEvaluation {
            description: criterion.to_string(),
            met: false,
            evidence: "此条件需要 LLM Judge 评估".to_string(),
        }
    }

    /// 构建 LLM Judge 评估 prompt
    ///
    /// 对于规则无法判断的条件，构建一个 prompt 供独立 LLM 调用评估。
    pub fn build_judge_prompt(
        &self,
        evidence: &EvaluationEvidence,
        last_result: &GoalEvaluationResult,
    ) -> Option<String> {
        let goal = self.goal.as_ref()?;

        let mut prompt = format!(
            "你是目标评估 Judge。请判断以下目标是否已达成。\n\n\
             ## 目标\n\
             {}\n\n\
             ## 成功条件\n",
            goal.description
        );

        for (i, criterion) in goal.success_criteria.iter().enumerate() {
            let detail = last_result.details.get(i);
            let status = if let Some(d) = detail {
                if d.met {
                    "✓ 已满足"
                } else {
                    "✗ 未满足"
                }
            } else {
                "? 未评估"
            };
            prompt.push_str(&format!("{}. [{}] {}\n", i + 1, status, criterion));
            if let Some(d) = detail {
                prompt.push_str(&format!("   证据: {}\n", d.evidence));
            }
        }

        prompt.push_str("\n## 当前证据\n");
        if let Some(ref tool_result) = evidence.last_tool_result {
            prompt.push_str(&format!(
                "最近工具结果: {}\n",
                Self::truncate(tool_result, 500)
            ));
        }
        if let Some(ref output) = evidence.last_iteration_output {
            prompt.push_str(&format!("最近迭代输出: {}\n", Self::truncate(output, 500)));
        }
        if !evidence.modified_files.is_empty() {
            prompt.push_str(&format!(
                "修改的文件: {}\n",
                evidence.modified_files.join(", ")
            ));
        }
        if let Some(ref test) = evidence.test_result {
            prompt.push_str(&format!(
                "测试结果: {} 通过 / {} 失败 / {} 忽略\n",
                test.passed, test.failed, test.ignored
            ));
        }
        if let Some(ref comp) = evidence.compilation_status {
            prompt.push_str(&format!(
                "编译状态: {} ({} 错误, {} 警告)\n",
                if comp.success { "成功" } else { "失败" },
                comp.error_count,
                comp.warning_count
            ));
        }

        prompt.push_str(
            "\n## 评估要求\n\
             请逐条评估成功条件是否满足并给出最终结论。\n\
             输出 JSON 格式：\n\
             ```json\n\
             {\n\
               \"criteria_evaluations\": [\n\
                 {\"index\": 1, \"met\": true/false, \"reason\": \"...\"}\n\
               ],\n\
               \"all_satisfied\": true/false,\n\
               \"confidence\": 0.0-1.0,\n\
               \"summary\": \"...\"\n\
             }\n\
             ```",
        );

        Some(prompt)
    }

    /// 构建 Goal Gate 用的 LLM Judge prompt（无需显式 GoalCondition）
    ///
    /// 与 `build_judge_prompt` 不同，此方法不依赖预先设置的 GoalCondition，
    /// 而是基于"用户原始请求"和"模型最终回复"直接构建评估 prompt。
    /// 适用于 `goal_gate_check` 场景：启发式规则无法明确判定时，
    /// 让独立 LLM 评估模型回复是否真正满足了用户请求。
    pub fn build_gate_judge_prompt(
        &self,
        user_request: &str,
        assistant_response: &str,
        evidence: &EvaluationEvidence,
    ) -> String {
        let mut prompt = String::new();
        prompt.push_str("你是任务完成度评估 Judge。判断助手回复是否真正完成了用户请求。\n\n");
        prompt.push_str("## 用户请求\n");
        prompt.push_str(user_request);
        prompt.push_str("\n\n## 助手最终回复\n");
        prompt.push_str(&Self::truncate(assistant_response, 2000));

        // 用户显式注册的目标条件（/goal set）：judge 必须同时对照它评估。
        // 此前该字段从未进入任何判定路径——/goal set 是一个全端面死命令。
        if let Some(goal) = &self.goal {
            prompt.push_str(&format!(
                "\n\n## 用户注册的目标条件（除用户请求外必须逐条核对）\n目标类型: {:?}\n目标描述: {}\n",
                goal.goal_type, goal.description
            ));
            if !goal.success_criteria.is_empty() {
                prompt.push_str("达成标准:\n");
                for (i, c) in goal.success_criteria.iter().enumerate() {
                    prompt.push_str(&format!("{}. {}\n", i + 1, c));
                }
            }
        }

        if !evidence.modified_files.is_empty() {
            prompt.push_str(&format!(
                "\n\n## 已修改文件\n{}\n",
                evidence.modified_files.join(", ")
            ));
        }
        if let Some(ref tool_result) = evidence.last_tool_result {
            prompt.push_str(&format!(
                "\n## 最近工具结果\n{}\n",
                Self::truncate(tool_result, 500)
            ));
        }

        prompt.push_str(
            "\n## 评估要求\n\
             请判断助手回复是否真正完成了用户请求。考虑：\n\
             1. 用户请求的核心目标是否已达成\n\
             2. 助手是否只提问或给出过短回复，没有实际工作\n\
             3. 需要工具操作时，助手是否已执行相关操作\n\n\
             输出 JSON 格式：\n\
             ```json\n\
             {\n\
               \"criteria_evaluations\": [\n\
                 {\"index\": 1, \"met\": true/false, \"reason\": \"...\"}\n\
               ],\n\
               \"all_satisfied\": true/false,\n\
               \"confidence\": 0.0-1.0,\n\
               \"summary\": \"简要说明评估结论\"\n\
             }\n\
             ```",
        );
        prompt
    }

    /// 解析 LLM Judge 的响应
    pub fn parse_judge_response(response: &str) -> Option<JudgeResponse> {
        // 提取 JSON 块
        let json_str = if let Some(start) = response.find("```json") {
            let after = &response[start + 7..];
            if let Some(end) = after.find("```") {
                &after[..end]
            } else {
                response
            }
        } else if let Some(start) = response.find('{') {
            if let Some(end) = response.rfind('}') {
                // R15-DEEP-025: 防御畸形响应（如 "}abc{"）导致切片越界 panic。
                // find('{') 返回首个 '{' 位置，rfind('}') 返回最后一个 '}' 位置。
                // 若 end < start（如 "}abc{" 中 start=4, end=0），
                // response[start..=end] 会因 start > end 触发 slice panic。
                if end >= start {
                    &response[start..=end]
                } else {
                    response
                }
            } else {
                response
            }
        } else {
            response
        };

        serde_json::from_str(json_str).ok()
    }

    /// 截断字符串
    fn truncate(s: &str, max_chars: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        if chars.len() <= max_chars {
            return s.to_string();
        }
        let truncated: String = chars.iter().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

impl Default for GoalEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// LLM Judge 的响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgeResponse {
    pub criteria_evaluations: Vec<JudgeCriterionEval>,
    pub all_satisfied: bool,
    pub confidence: f64,
    pub summary: String,
}

/// Judge 对单个条件的评估
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgeCriterionEval {
    pub index: usize,
    pub met: bool,
    pub reason: String,
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gate_judge_prompt_includes_registered_goal() {
        // /goal set 注册的目标条件必须进入 judge prompt——此前 goal 字段
        // 从未进入任何判定路径，/goal set 是 CLI/GUI 全端面死命令
        let mut evaluator = GoalEvaluator::new();
        evaluator.set_goal(GoalCondition::custom(
            "支持 UTF-8 文件读写",
            vec!["load/save 不乱码".to_string()],
        ));
        let prompt = evaluator.build_gate_judge_prompt(
            "做文件读写",
            "已完成",
            &EvaluationEvidence {
                modified_files: vec![],
                ..Default::default()
            },
        );
        assert!(prompt.contains("用户注册的目标条件"), "prompt 应携带目标段");
        assert!(prompt.contains("支持 UTF-8 文件读写"));
        assert!(prompt.contains("load/save 不乱码"));

        // 未注册时不含目标段（行为不变）
        let evaluator = GoalEvaluator::new();
        let prompt = evaluator.build_gate_judge_prompt(
            "做文件读写",
            "已完成",
            &EvaluationEvidence {
                modified_files: vec![],
                ..Default::default()
            },
        );
        assert!(!prompt.contains("用户注册的目标条件"));
    }

    #[test]
    fn test_goal_task_completion() {
        let goal = GoalCondition::task_completion(
            "实现用户登录功能",
            vec![
                "登录页面存在".to_string(),
                "所有测试通过".to_string(),
                "编译无错误".to_string(),
            ],
        );
        assert_eq!(goal.goal_type, GoalType::TaskCompletion);
        assert_eq!(goal.success_criteria.len(), 3);
        assert!(!goal.completed);
    }

    #[test]
    fn test_goal_test_pass() {
        let goal = GoalCondition::test_pass("确保所有测试通过");
        assert_eq!(goal.goal_type, GoalType::TestPass);
        assert!(!goal.success_criteria.is_empty());
    }

    #[test]
    fn test_goal_file_existence() {
        let goal = GoalCondition::file_existence(
            "创建必要文件",
            vec!["src/main.rs".to_string(), "src/lib.rs".to_string()],
        );
        assert_eq!(goal.goal_type, GoalType::FileExistence);
        assert!(goal.success_criteria[0].contains("src/main.rs"));
        assert!(goal.success_criteria[1].contains("src/lib.rs"));
    }

    #[test]
    fn test_goal_custom() {
        let goal =
            GoalCondition::custom("自定义目标", vec!["条件A".to_string(), "条件B".to_string()]);
        assert_eq!(goal.goal_type, GoalType::Custom);
    }

    #[test]
    fn test_with_max_iterations() {
        let goal = GoalCondition::task_completion("test", vec!["条件".to_string()])
            .with_max_iterations(10);
        assert_eq!(goal.max_iterations, 10);
    }

    #[test]
    fn test_evaluator_no_goal() {
        let mut evaluator = GoalEvaluator::new();
        assert!(!evaluator.has_goal());

        let evidence = EvaluationEvidence::default();
        let result = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(!result.satisfied);
        assert_eq!(result.criteria_total, 0);
    }

    #[test]
    fn test_evaluator_set_and_clear_goal() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::test_pass("测试通过");
        evaluator.set_goal(goal);
        assert!(evaluator.has_goal());

        evaluator.clear_goal();
        assert!(!evaluator.has_goal());
    }

    #[test]
    fn test_evaluate_all_criteria_met() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion(
            "完成任务",
            vec!["所有测试通过".to_string(), "编译无错误".to_string()],
        );
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 10,
                failed: 0,
                ignored: 1,
                total: 11,
            }),
            compilation_status: Some(CompilationStatus {
                success: true,
                error_count: 0,
                warning_count: 2,
            }),
            ..Default::default()
        };

        let result = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(result.satisfied);
        assert_eq!(result.criteria_met, 2);
        assert_eq!(result.criteria_total, 2);
        assert!(result.confidence > 0.99);
    }

    #[test]
    fn test_evaluate_partial_criteria() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion(
            "完成任务",
            vec!["所有测试通过".to_string(), "编译无错误".to_string()],
        );
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 8,
                failed: 2,
                ignored: 0,
                total: 10,
            }),
            compilation_status: Some(CompilationStatus {
                success: true,
                error_count: 0,
                warning_count: 0,
            }),
            ..Default::default()
        };

        let result = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(!result.satisfied);
        assert_eq!(result.criteria_met, 1);
        assert_eq!(result.criteria_total, 2);
        assert!((result.confidence - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_evaluate_max_iterations() {
        let mut evaluator = GoalEvaluator::new();
        let goal =
            GoalCondition::task_completion("test", vec!["条件".to_string()]).with_max_iterations(5);
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence::default();
        let result = evaluator.evaluate(&evidence, 5).unwrap();
        // R12-GOAL-001：满迭代且条件未满足时不得误报成功
        assert!(!result.satisfied);
        assert!(result.summary.contains("强制停止"));
        assert_eq!(result.confidence, 0.0);
        // 满迭代仍需强制停止循环
        assert!(evaluator.goal().unwrap().completed);
    }

    #[test]
    fn test_evaluate_file_existence() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::file_existence("创建文件", vec!["src/main.rs".to_string()]);
        evaluator.set_goal(goal);

        // 文件未修改
        let evidence = EvaluationEvidence {
            modified_files: vec![],
            ..Default::default()
        };
        let result = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(!result.satisfied);

        // 文件已修改
        let evidence = EvaluationEvidence {
            modified_files: vec!["src/main.rs".to_string()],
            ..Default::default()
        };
        let result = evaluator.evaluate(&evidence, 2).unwrap();
        assert!(result.satisfied);
    }

    #[test]
    fn test_evaluate_no_evidence() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion(
            "test",
            vec!["所有测试通过".to_string(), "编译无错误".to_string()],
        );
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence::default();
        let result = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(!result.satisfied);
        assert_eq!(result.criteria_met, 0);
    }

    #[test]
    fn test_evaluate_marks_completed() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion("test", vec!["所有测试通过".to_string()]);
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 5,
                failed: 0,
                ignored: 0,
                total: 5,
            }),
            ..Default::default()
        };

        let _ = evaluator.evaluate(&evidence, 1).unwrap();
        assert!(evaluator.goal().unwrap().completed);
    }

    #[test]
    fn test_test_result_all_passed() {
        let result = TestResultSummary {
            passed: 10,
            failed: 0,
            ignored: 1,
            total: 11,
        };
        assert!(result.all_passed());

        let result = TestResultSummary {
            passed: 9,
            failed: 1,
            ignored: 0,
            total: 10,
        };
        assert!(!result.all_passed());
    }

    #[test]
    fn test_test_result_pass_rate() {
        let result = TestResultSummary {
            passed: 8,
            failed: 2,
            ignored: 0,
            total: 10,
        };
        assert!((result.pass_rate() - 0.8).abs() < 0.01);

        let result = TestResultSummary {
            passed: 0,
            failed: 0,
            ignored: 0,
            total: 0,
        };
        assert_eq!(result.pass_rate(), 0.0);
    }

    #[test]
    fn test_build_judge_prompt() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion(
            "实现功能X",
            vec![
                "所有测试通过".to_string(),
                "代码覆盖率不低于 80%".to_string(),
            ],
        );
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 10,
                failed: 0,
                ignored: 0,
                total: 10,
            }),
            modified_files: vec!["src/feature.rs".to_string()],
            ..Default::default()
        };

        let first_result = evaluator.evaluate(&evidence, 1).unwrap();
        let prompt = evaluator.build_judge_prompt(&evidence, &first_result);

        assert!(prompt.is_some());
        let prompt = prompt.unwrap();
        assert!(prompt.contains("实现功能X"));
        assert!(prompt.contains("所有测试通过"));
        assert!(prompt.contains("覆盖率"));
        assert!(prompt.contains("JSON"));
    }

    #[test]
    fn test_build_judge_prompt_no_goal() {
        let evaluator = GoalEvaluator::new();
        let evidence = EvaluationEvidence::default();
        let fake_result = GoalEvaluationResult {
            satisfied: false,
            criteria_met: 0,
            criteria_total: 0,
            details: vec![],
            summary: "test".to_string(),
            confidence: 0.0,
        };
        let prompt = evaluator.build_judge_prompt(&evidence, &fake_result);
        assert!(prompt.is_none());
    }

    #[test]
    fn test_parse_judge_response_json_block() {
        let response = r#"评估结果如下：
```json
{
  "criteria_evaluations": [
    {"index": 1, "met": true, "reason": "测试通过"},
    {"index": 2, "met": false, "reason": "覆盖率不足"}
  ],
  "all_satisfied": false,
  "confidence": 0.7,
  "summary": "1/2 条件满足"
}
```
"#;
        let parsed = GoalEvaluator::parse_judge_response(response);
        assert!(parsed.is_some());
        let parsed = parsed.unwrap();
        assert!(!parsed.all_satisfied);
        assert_eq!(parsed.criteria_evaluations.len(), 2);
        assert!(parsed.criteria_evaluations[0].met);
        assert!(!parsed.criteria_evaluations[1].met);
        assert!((parsed.confidence - 0.7).abs() < 0.01);
    }

    #[test]
    fn test_parse_judge_response_raw_json() {
        let response = r#"{"criteria_evaluations": [{"index": 1, "met": true, "reason": "ok"}], "all_satisfied": true, "confidence": 0.95, "summary": "全部满足"}"#;
        let parsed = GoalEvaluator::parse_judge_response(response);
        assert!(parsed.is_some());
        let parsed = parsed.unwrap();
        assert!(parsed.all_satisfied);
        assert_eq!(parsed.criteria_evaluations.len(), 1);
    }

    #[test]
    fn test_parse_judge_response_invalid() {
        let parsed = GoalEvaluator::parse_judge_response("not json at all");
        assert!(parsed.is_none());
    }

    #[test]
    fn test_evaluate_custom_criteria() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::custom(
            "自定义",
            vec!["所有测试通过".to_string(), "自定义条件需要评估".to_string()],
        );
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 5,
                failed: 0,
                ignored: 0,
                total: 5,
            }),
            ..Default::default()
        };

        let result = evaluator.evaluate(&evidence, 1).unwrap();
        // 测试通过条件满足，但自定义条件需要 LLM 评估（标记为未满足）
        assert!(!result.satisfied);
        assert_eq!(result.criteria_met, 1);
        assert_eq!(result.criteria_total, 2);
        assert!(result.details[1].evidence.contains("LLM"));
    }

    #[test]
    fn test_evaluate_increments_count() {
        let mut evaluator = GoalEvaluator::new();
        let goal = GoalCondition::task_completion("test", vec!["所有测试通过".to_string()]);
        evaluator.set_goal(goal);

        let evidence = EvaluationEvidence {
            test_result: Some(TestResultSummary {
                passed: 0,
                failed: 1,
                ignored: 0,
                total: 1,
            }),
            ..Default::default()
        };

        let _ = evaluator.evaluate(&evidence, 1).unwrap();
        assert_eq!(evaluator.goal().unwrap().evaluation_count, 1);

        let _ = evaluator.evaluate(&evidence, 2).unwrap();
        assert_eq!(evaluator.goal().unwrap().evaluation_count, 2);
    }

    #[test]
    fn test_truncate() {
        assert_eq!(GoalEvaluator::truncate("short", 10), "short");
        let long = "a".repeat(100);
        let truncated = GoalEvaluator::truncate(&long, 10);
        assert!(truncated.ends_with("..."));
        assert!(truncated.len() < long.len());
    }
}
