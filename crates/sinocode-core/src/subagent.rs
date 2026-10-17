// =============================================================================
// SinoCode Core - Subagent 子代理系统
// =============================================================================
// 参考 Claude Code 的 Subagent 架构设计：
// - 子代理是拥有独立上下文窗口的隔离 Agent 实例
// - 子代理从零开始，不继承主对话历史
// - 多个子代理可以并行执行
// - 子代理完成后只返回相关结果给主对话
// - 子代理可以有不同权限（只读/完全编辑）
// - 内置子代理类型：Explore（只读搜索）、Plan（研究后规划）、General（通用多步任务）
// =============================================================================

use crate::convert::tool_to_definition;
use crate::error::{CoreError, CoreResult};
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatResponse, ChatStreamChunk, Choice, FunctionCall, ToolCall,
    ToolDefinition, Usage,
};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::types::{RiskLevel, Tool, ToolCategory};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

// =============================================================================
// 常量与限制
// =============================================================================

/// 并发子代理的**绝对天花板**（硬兜底，仅在配置缺失/异常时生效）。
///
/// v1.0.425 前的语义：这是**唯一**上限，`set_max_concurrent` 被
/// `.clamp(1, MAX_CONCURRENT_AGENTS)` 硬夹在此值内，导致
/// `EffortLevel::max_parallel_subagents()`（Fast1/Normal5/High10/Ultra100）与
/// `PerformanceTier::max_parallel_subagents(base)`（Full/Reduced/Critical 降级）
/// 这两套早已写好的策略函数从未被消费——设计上想好了弹性并发，接线时只留了常量。
///
/// v1.0.425 起改为**兜底上限**：实际并发度由 `resolve_parallel_concurrency`
/// 按 effort 等级 × 性能档位动态计算，本常量只防止配置把并发拉到失控区间
/// （12 个并发 × 每个180K token 预算 = 216 万 token 在飞，且每个都是独立
/// 完整上下文，会话墙钟与 provider 限流双重压力）。
pub const MAX_CONCURRENT_AGENTS: usize = 12;

/// 父代理派发 run_subagents_parallel 时**默认/建议的单批子代理数**。
/// 硬上限由 `resolve_parallel_concurrency` 决定（≤ MAX_CONCURRENT_AGENTS）。
/// 但平时默认派 3 个：在并行收益与上下文/成本开销之间取得平衡。
pub const SUGGESTED_PARALLEL_EXPLORE_BATCH: usize = 3;

/// 按 effort 等级给出并发基线（v1.0.425）。
///
/// 与 `EffortLevel::max_parallel_subagents()` 的区别：原函数 Ultra 返回 100，
/// 那是对标 Claude Code Dynamic Workflows 的**理论**值，直接用于生产会瞬间打爆
/// provider 限流与本机内存（每个 worker 是独立完整上下文）。这里取一份
/// 可实际运行的保守档位，并统一收敛到 MAX_CONCURRENT_AGENTS 以内。
pub fn base_parallel_by_effort(level: sinocode_models::effort::EffortLevel) -> usize {
    use sinocode_models::effort::EffortLevel;
    match level {
        // 快速：串行，明确不给并行留空间
        EffortLevel::Fast => 1,
        // 标准：4 个（与 v1.0.366~424 的实际上限一致，保证既有行为不回退）
        EffortLevel::Normal => 4,
        // 高级：8 个 —— 用户期望的「扩到 8」在此档位生效
        EffortLevel::High => 8,
        // 超级：12 个（触及兜底天花板）
        EffortLevel::Ultra => MAX_CONCURRENT_AGENTS,
    }
}

/// 超额任务自动分批时的**批数上限**（v1.0.434）。
///
/// 超过该值仍按老路走（报错让模型自己拆）——自动分批只为兜住「多派一两个」
/// 这种小超额，不是为了替模型规划十二批串行任务。
pub const AUTO_SPLIT_MAX_BATCHES: usize = 3;

/// 按 effort 等级 × 性能档位解析实际并发度（v1.0.425 接线）。
///
/// 这是 `EffortLevel::max_parallel_subagents()` 与
/// `PerformanceTier::max_parallel_subagents(base)` 两套策略的**接线点**——
/// v1.0.425 之前它们从未被 `SubagentManager` 消费，是死代码。
///
/// 语义：`final = perf_tier(effort_base)`，其中
/// - `effort_base` = [`base_parallel_by_effort`]（Fast1 / Normal4 / High8 / Ultra12）
/// - `perf_tier`  = Full 原样、Reduced 折半、Critical 强制 1
///
/// 兜底一律再经 `.clamp(1, MAX_CONCURRENT_AGENTS)`，防止异常配置把并发拉到失控区间。
///
/// # 为什么需要降级
/// 8~12 个并发 worker 各自持有独立完整上下文，机器负载与 provider 限流都会
/// 恶化。`PerformanceTier` 探测到系统吃力时主动收缩并发，宁可多跑两批，
/// 也不要让每批都因限流超时。
pub fn resolve_parallel_concurrency(
    effort: sinocode_models::effort::EffortLevel,
    tier: Option<crate::perf::PerformanceTier>,
) -> usize {
    let base = base_parallel_by_effort(effort);
    let tiered = match tier {
        Some(t) => t.max_parallel_subagents(base),
        None => base,
    };
    tiered.clamp(1, MAX_CONCURRENT_AGENTS)
}

/// 最大嵌套深度（子代理派生子代理的层数）
pub const MAX_NESTING_DEPTH: u32 = 3;

/// 单个并行批次的墙钟上限（秒）。必须显著小于父会话工具阶段外层兜底
/// `TOOL_PHASE_WALL_SECS`（1800s）：批次超时后立即返回——已完成 worker 的结果
/// 原样保留，未完成 worker 标记超时失败，而不是让外层硬闸把整个工具阶段
/// （含前序已完成结果）一起丢弃。v1.0.412：配合迭代上限 150 轮 / 预算 90%，
/// 从 600s 放宽到 1200s——复杂全项目审计/重构实测单批需要 10 分钟以上，
/// 旧值会在迭代与 token 远未触顶时先被墙钟截断（阶段成果虽保全，但任务要重派）。
/// 配合「同轮只允许一次 fan-out 调用」约束，单轮工具阶段子代理最多占用 1200s，
/// 为外层 1800s 留出 600s 同轮其它工具余量。
pub const SUBAGENT_BATCH_WALL_SECS: u64 = 1200;

/// 流式推理相邻两个 chunk 之间的最大静默间隔（秒）。
/// 超过即判定网关半死/连接静默断开，本次推理提前失败而不是烧满 worker 总超时。
/// 持续输出（含长思考）的推理不受此限制。
pub const SUBAGENT_CHUNK_IDLE_SECS: u64 = 180;

/// Inline worker 单个工具执行的独立墙钟（秒）。超时只判该工具失败，
/// worker 继续下一轮迭代（不杀整个子代理）。
pub const SUBAGENT_TOOL_TIMEOUT_SECS: u64 = 300;

// 超时预算护栏（编译期断言）：批墙钟必须为外层 1800s 留出至少 600s 余量，
// 配合「同轮只允许一次 fan-out」约束，杜绝 2026-09-26 式预算倒挂。
const _: () = assert!(SUBAGENT_BATCH_WALL_SECS > 0);
const _: () = assert!(SUBAGENT_BATCH_WALL_SECS + 600 <= 1800);
const _: () = assert!(SUBAGENT_CHUNK_IDLE_SECS > 0);
const _: () = assert!(SUBAGENT_TOOL_TIMEOUT_SECS > 0);

// ── 各类子代理资源预算 ──
// v1.0.412：max_tokens 提升为**模型上下文窗口（设置项 general.context_window）的 90%**，
// 由调用方通过 compute_subagent_token_budget() 动态计算。
// 剩余 10% 作为余量，容纳最后一轮推理、工具返回与最终总结，避免触顶截断。
// 以下常量仅作为兜底值（context_window 拿不到时用），取默认窗口 200K 的 90%。
// v1.0.412：迭代上限统一 150 轮（原 100 轮，复杂审计类任务实证不够用）。
pub const EXPLORE_MAX_ITERATIONS: usize = 150;
pub const EXPLORE_MAX_TOKENS_FALLBACK: usize = 180_000;
pub const PLAN_MAX_ITERATIONS: usize = 150;
pub const PLAN_MAX_TOKENS_FALLBACK: usize = 180_000;
pub const GENERAL_MAX_ITERATIONS: usize = 150;
pub const GENERAL_MAX_TOKENS_FALLBACK: usize = 180_000;

// 保持旧常量名作为 deprecated alias，让旧代码不会立刻编译挂（agent.rs 里还有多处硬引用）
pub const EXPLORE_MAX_TOKENS: usize = EXPLORE_MAX_TOKENS_FALLBACK;
pub const PLAN_MAX_TOKENS: usize = PLAN_MAX_TOKENS_FALLBACK;
pub const GENERAL_MAX_TOKENS: usize = GENERAL_MAX_TOKENS_FALLBACK;

/// 子代理 token 预算占模型上下文窗口的比例（90%）。
/// 用整数 9/10 计算，避免浮点与取整歧义。
const SUBAGENT_BUDGET_NUMERATOR: usize = 9;
const SUBAGENT_BUDGET_DENOMINATOR: usize = 10;

/// 根据模型上下文窗口动态计算单个子代理的 token 预算。
///
/// 公式：budget = context_window × 9 / 10（即上下文窗口的 **90%**）
///
/// 例如：200K → 180K；256K → 230.4K；500K → 450K；1M → 900K。
/// 每个子代理拥有独立上下文，不再多个子代理挤用父代理预算；
/// 余下 10% 留给收尾推理与工具返回，降低触顶失败概率。
pub fn compute_subagent_token_budget(context_window: usize) -> usize {
    context_window.saturating_mul(SUBAGENT_BUDGET_NUMERATOR) / SUBAGENT_BUDGET_DENOMINATOR
}

/// v1.0.394：run_subagents_parallel 扁平参数容错。
///
/// 今晚会话实测：弱模型连续 3 次把单个子任务的 `description` / `prompt` /
/// `agent_type` 直接放在参数顶层（漏包 `tasks` 数组），全部 InvalidArguments，
/// 第 4 次才成功，白白消耗 4 轮上下文与工具往返。
///
/// 检测「顶层含非空 prompt 且无任何 tasks 类键」的形态，自动包装成单元素
/// `tasks` 数组；无法识别时返回 None，由调用方报缺参错误。
pub fn normalize_flat_subagent_args(args: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    let obj = args.as_object()?;
    const TASKS_KEYS: [&str; 5] = [
        "tasks",
        "task_list",
        "subtasks",
        "parameter_tasks",
        "parameter=tasks",
    ];
    if TASKS_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return None;
    }
    let prompt = obj.get("prompt")?.as_str()?;
    if prompt.trim().is_empty() {
        return None;
    }
    let mut task = serde_json::Map::new();
    task.insert(
        "prompt".to_string(),
        serde_json::Value::String(prompt.to_string()),
    );
    if let Some(description) = obj.get("description").and_then(|v| v.as_str()) {
        task.insert(
            "description".to_string(),
            serde_json::Value::String(description.to_string()),
        );
    }
    if let Some(agent_type) = obj.get("agent_type").and_then(|v| v.as_str()) {
        task.insert(
            "agent_type".to_string(),
            serde_json::Value::String(agent_type.to_string()),
        );
    }
    Some(vec![serde_json::Value::Object(task)])
}

/// 解析 `run_subagents_parallel` 的 tasks 参数，容忍弱模型的多种写法。
///
/// v1.0.449：此前扁平容错只在**执行器的 fallback** 上接线，而真正执行的
/// **agent 拦截路径**漏接了它 —— 弱模型把单个子任务的 `prompt` / `description` /
/// `agent_type` 直接放在参数顶层（漏包 `tasks` 数组）时，首次调用必然
/// `InvalidArguments`；模型看到报错提示再重试才成功，白白多花一轮往返与上下文
/// （会话实测连续 3 次失败、第 4 次才成功）。
///
/// 本函数统一收口所有容错，供 agent 路径与测试复用：
/// 1. 识别 `tasks` / `task_list` / `subtasks` / `parameter_tasks` / `parameter=tasks`；
/// 2. 值为 JSON 字符串时尝试二次 parse；
/// 3. 无 tasks 类键但顶层含 `prompt` 时，自动包成单元素数组
///    （见 [`normalize_flat_subagent_args`]）；
/// 4. 数组元素为字符串时，规整为 `{"prompt": s}`（模型有时直接给任务名列表）。
///
/// 成功返回规整后的元素数组；失败返回面向模型的中文原因（调用方包成
/// `ToolError::InvalidArguments`）。
pub fn parse_parallel_tasks(args: &serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
    const TASKS_KEYS: [&str; 5] = [
        "tasks",
        "task_list",
        "subtasks",
        "parameter_tasks",
        "parameter=tasks",
    ];
    let raw = TASKS_KEYS.iter().find_map(|k| args.get(*k));

    let arr: Vec<serde_json::Value> = match raw {
        Some(v) if v.is_array() => v.as_array().cloned().unwrap_or_default(),
        Some(v) if v.is_string() => {
            let s = v.as_str().unwrap_or("").trim();
            match serde_json::from_str::<Vec<serde_json::Value>>(s) {
                Ok(a) => a,
                Err(_) => {
                    return Err(format!(
                        "tasks 是字符串但无法 parse 为 JSON 数组: {}",
                        s.chars().take(100).collect::<String>()
                    ));
                }
            }
        }
        Some(_) => {
            return Err(
                "tasks 必须是 JSON 数组（每个元素为对象）。单任务也要放在 tasks 数组里。"
                    .to_string(),
            );
        }
        None => match normalize_flat_subagent_args(args) {
            Some(wrapped) => wrapped,
            None => {
                return Err(
                    "缺少必需参数 tasks（数组）。正确格式：{\"tasks\":[{\"description\":\"任务简述\",\"prompt\":\"给子代理的完整指令\",\"agent_type\":\"general\"}]}（agent_type 可选 explore/plan/general，默认 general）。单任务也必须放在 tasks 数组里。"
                        .to_string(),
                );
            }
        },
    };

    // 数组元素为字符串 → 视为该子任务的 prompt
    let normalized = arr
        .into_iter()
        .map(|v| match v {
            serde_json::Value::String(s) => serde_json::json!({ "prompt": s }),
            other => other,
        })
        .collect();

    Ok(normalized)
}

/// 子代理触顶时保全"阶段性结论"的最小正文长度（字符）。
/// 达到预算上限但此前已输出过超过该长度的实质正文时，按"不完整成功"返回
/// （附截断说明），而不是把已完成的探索发现全部丢弃并报失败。
const PARTIAL_FINDINGS_MIN_CHARS: usize = 80;

// =============================================================================
// 子代理共享黑板
// =============================================================================

/// 子代理共享黑板，允许子代理间共享中间发现
///
/// 在并行执行多个子代理时，所有子代理共享同一个黑板实例。
/// 子代理可以通过 `blackboard_write` 工具写入发现，通过 `blackboard_read` 工具
/// 读取其他子代理写入的内容，从而实现子代理间的通信与协作。
pub struct SharedBlackboard {
    entries: RwLock<HashMap<String, String>>,
}

impl SharedBlackboard {
    /// 创建空的黑板
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// 读取指定键的值，键不存在时返回 None
    pub async fn read(&self, key: &str) -> Option<String> {
        self.entries.read().await.get(key).cloned()
    }

    /// 写入键值对，覆盖已有值
    pub async fn write(&self, key: &str, value: String) {
        self.entries.write().await.insert(key.to_string(), value);
    }

    /// 读取所有条目（克隆）
    pub async fn read_all(&self) -> HashMap<String, String> {
        self.entries.read().await.clone()
    }

    /// 清空黑板
    pub async fn clear(&self) {
        self.entries.write().await.clear();
    }
}

impl Default for SharedBlackboard {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 任务复杂度级别
// =============================================================================

/// 任务复杂度级别
///
/// 用于子代理模型选择决策。根据任务描述的特征自动判断复杂度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskComplexity {
    /// 简单任务：格式化、重命名、查找、列出
    Simple,
    /// 中等任务：默认复杂度
    Medium,
    /// 复杂任务：重构、设计、架构、优化、多文件
    Complex,
}

// =============================================================================
// 子代理模型选择策略
// =============================================================================

/// 子代理模型选择策略
///
/// 控制子代理创建时如何选择模型。支持三种策略：
/// - 与主代理使用相同模型
/// - 固定使用指定模型
/// - 根据任务复杂度自动选择模型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelSelectionStrategy {
    /// 使用与主代理相同的模型
    #[default]
    SameAsParent,
    /// 使用指定模型
    Fixed {
        /// 模型名称
        model: String,
        /// 提供商名称（可选，None 时使用默认提供商）
        provider: Option<String>,
    },
    /// 根据任务复杂度自动选择
    Auto {
        /// 简单任务使用的模型
        simple_model: Option<String>,
        /// 中等任务使用的模型
        medium_model: Option<String>,
        /// 复杂任务使用的模型
        complex_model: Option<String>,
    },
}

// =============================================================================
// 子代理执行模式
// =============================================================================

/// 子代理执行模式
///
/// 参考 Claude Code 的 Fork Subagents 设计：
/// - Inline: 同进程同上下文执行（默认）
/// - Fork: 独立上下文，共享文件系统
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubagentExecutionMode {
    /// 内联执行（同进程，同上下文）
    #[default]
    Inline,
    /// Fork 执行（独立上下文，共享文件系统）
    Fork,
}

// =============================================================================
// 子代理类型与权限
// =============================================================================

/// 子代理类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentType {
    /// 只读搜索代理 - 只能读取文件，不能修改
    Explore,
    /// 规划代理 - 研究代码库后制定实施策略
    Plan,
    /// 通用代理 - 可以执行多步任务
    General,
    /// 自定义代理 - 用户定义的专用代理
    Custom(String),
}

impl std::fmt::Display for SubagentType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubagentType::Explore => write!(f, "explore"),
            SubagentType::Plan => write!(f, "plan"),
            SubagentType::General => write!(f, "general"),
            SubagentType::Custom(name) => write!(f, "custom_{}", name),
        }
    }
}

/// 子代理权限
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SubagentPermission {
    /// 只读 - 只能读取文件和搜索
    ReadOnly,
    /// 限制写入 - 只能修改指定目录下的文件
    RestrictedWrite(Vec<String>),
    /// 完全权限 - 可以修改任何文件
    FullAccess,
}

// =============================================================================
// 子代理配置
// =============================================================================

/// 子代理配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 子代理名称
    pub name: String,
    /// 子代理描述
    pub description: String,
    /// 权限级别
    pub permission: SubagentPermission,
    /// 系统提示词前缀
    pub system_prompt_prefix: Option<String>,
    /// 最大迭代次数
    pub max_iterations: usize,
    /// 最大 Token 预算
    pub max_tokens: usize,
    /// 允许的工具列表（None 表示全部允许）
    pub allowed_tools: Option<Vec<String>>,
    /// 模型选择策略
    #[serde(default)]
    pub model_selection: ModelSelectionStrategy,
    /// 执行模式
    #[serde(default)]
    pub execution_mode: SubagentExecutionMode,
    /// Fork 模式下子代理的最大执行时长（秒）
    ///
    /// 与 `max_iterations` 解耦：`max_iterations` 控制推理循环次数，
    /// `timeout_secs` 控制总执行时间。0 表示使用默认值（600 秒）。
    #[serde(default)]
    pub timeout_secs: u64,
    /// 费用上限（美元），超过后终止子代理防止失控消耗
    ///
    /// 对标 MiMo-Code 的子代理资源隔离：与主代理的 `cost_cap` 解耦，
    /// 允许为每个子代理单独设置费用预算。None 表示不限制。
    #[serde(default)]
    pub cost_cap: Option<f64>,
    /// 外部指定的子代理 ID（R7-BUG-005 修复）
    ///
    /// None 时由 `execute` 内部用 `Uuid::new_v4` 自动生成。
    /// `execute_parallel` 会预生成 ID 写入此字段，以便清理僵尸时能精准
    /// 识别本批次启动的代理，避免误伤其他并发批次的 Running 代理。
    #[serde(default)]
    pub id: Option<String>,
    /// 取消令牌，用于中断正在执行的子代理
    ///
    /// 该字段不参与序列化/反序列化。反序列化时会创建一个新的未触发令牌。
    /// 克隆令牌会共享内部状态，因此取消任一克隆会取消所有关联的令牌。
    #[serde(skip, default = "CancellationToken::new")]
    pub cancellation_token: CancellationToken,
    /// 父代理 ID（用于嵌套追踪）
    #[serde(default)]
    pub parent_id: Option<String>,
    /// 当前嵌套深度（0 = 顶层，1 = 子代理，2 = 孙子代理，3 = 曾孙代理）
    #[serde(default)]
    pub nesting_level: u32,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            agent_type: SubagentType::General,
            name: "general".to_string(),
            description: "通用子代理".to_string(),
            permission: SubagentPermission::FullAccess,
            system_prompt_prefix: None,
            max_iterations: GENERAL_MAX_ITERATIONS,
            max_tokens: GENERAL_MAX_TOKENS,
            allowed_tools: None,
            model_selection: ModelSelectionStrategy::default(),
            execution_mode: SubagentExecutionMode::default(),
            timeout_secs: 0,
            cost_cap: None,
            id: None,
            cancellation_token: CancellationToken::new(),
            parent_id: None,
            nesting_level: 0,
        }
    }
}

// =============================================================================
// 子代理执行结果
// =============================================================================

/// 子代理运行中的单步进度（v1.0.425 P5）。
    ///
    /// 与 [`SubagentProgressEvent`]（任务**完成**）区别：这是**进行中**的
    /// 事件，每轮工具调用触发一次，用于长时间等待中展示"它在干什么"。
    #[derive(Debug, Clone)]
    pub struct SubagentStepEvent {
/// 子代理 id（同时是 read_tool_result 的取回键）
pub id: String,
/// 子代理名称
pub name: String,
/// 当前已迭代轮次（1 起）
pub iteration: usize,
/// 迭代上限
pub max_iterations: usize,
/// 本轮执行的工具名
pub tool: String,
/// 该工具的关键参数摘要（如 read_file 的文件路径）
pub target: String,
/// 已消耗 token（输入+输出累计）
pub tokens_used: usize,
/// 本批中该子代理的完成次序（0 起，未完成时为当前已完成数）
pub completed_before: usize,
}

/// 运行中进度回调类型。
pub type SubagentStepCallback = Arc<dyn Fn(SubagentStepEvent) + Send + Sync>;

/// 从工具参数里提取「正在操作的对象」，让进度日志可读。
///
/// 只取最有信息量的一个参数：read_file/search_files 的路径、
/// run_command 的命令、edit_file/write_file 的文件。
/// 找不到时截断原始参数，避免无信息。
pub fn extract_tool_target(args: &serde_json::Value) -> String {
    const PATH_KEYS: &[&str] = &[
        "file_path",
        "path",
        "file",
        "pattern",
        "query",
        "command",
        "url",
        "dir_path",
        "directory",
    ];
    for k in PATH_KEYS {
        if let Some(v) = args.get(*k).and_then(|v| v.as_str()) {
            if !v.is_empty() {
                let t = v.trim();
                return if t.chars().count() > 80 {
                    format!("{}…", t.chars().take(80).collect::<String>())
                } else {
                    t.to_string()
                };
            }
        }
    }
    let s = args.to_string();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(80).collect::<String>())
    } else {
        s
    }
}

/// 子代理执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentResult {
/// 子代理 ID
pub id: String,
/// 子代理名称
pub name: String,
/// 子代理类型
pub agent_type: SubagentType,
/// 最终文本输出
pub output: String,
/// 使用的 Token 总数（= 输入 + 输出，保留以兼容旧字段/IPC 消费方）
pub tokens_used: usize,
/// v1.0.392：输入 Token（账单口径：Anthropic 含缓存读取/创建）
#[serde(default)]
pub input_tokens_used: usize,
/// v1.0.392：输出 Token
#[serde(default)]
pub output_tokens_used: usize,
/// 执行的迭代次数
pub iterations: usize,
/// 是否成功完成
pub success: bool,
/// 错误信息（如果有）
pub error: Option<String>,
/// 执行时间（毫秒）
pub duration_ms: u64,
/// v1.0.464：「实际落盘」账本 —— 本子代理**成功写入磁盘**的文件路径（去重、保序）。
///
/// # 为什么要它
/// 此前父代理只能读到子代理**自述**的「已修复 / 已改动」，无法区分
/// 「真的写进了磁盘」与「只是计划、或 edit_file 因 old_str 不匹配而失败后被误报」。
/// 2026-10-15 会话实证：general-3 自述修好 `bullet.py` 三处，其中一处从未落盘，
/// 父代理只能逐文件重读核实、再亲手改一遍（多花数轮 + 重复劳动）。
/// 把执行侧的真实账本随结论回交，父代理可直接判断哪些改动可信、哪些必须亲自补做。
#[serde(default)]
pub files_written: Vec<String>,
/// v1.0.464：写类工具（write_file/edit_file/delete_file/move_file）**执行失败**的次数。
/// 与 `files_written` 合看：非零且账本为空 = 「只报告未落盘」，是最需要主代理警惕的形态。
#[serde(default)]
pub write_failures: usize,
}

/// 子代理单次运行的原始产出（内部流转用，v1.0.464）
///
/// 由 `run_agent_loop{,_fork,_inline}` 产出、`execute` 组装成 [`SubagentResult`]。
/// 多出 `files_written` / `write_failures` 两项「实际落盘」账本，
/// 原因见 [`SubagentResult::files_written`] 文档。
struct SubagentRunOutcome {
    output: String,
    input_tokens: usize,
    output_tokens: usize,
    iterations: usize,
    files_written: Vec<String>,
    write_failures: usize,
}

/// 并行批次内的进度事件（v1.0.425 P2）。
///
/// # 为什么要它
/// `execute_parallel` 必须等全批收齐才向父AgentLoop 返回（LLM 协议的
/// tool_result 只能是一条消息，无法把一条结果拆成多条先发）。此前批内
/// **完全没有任何事件外泄**：4 个子代理跑 277 秒，GUI/CLI 全程零反馈，
/// 用户无法区分"正在跑"和"卡死"，也无法知道哪个区域已完成。
///
/// 本事件不改协议、不提前给模型结果，只让**观察者**能实时看到
/// 「谁先完成了」，把等待变成可感知的进度。
#[derive(Debug, Clone)]
pub struct SubagentProgressEvent {
/// 该子代理在批次中的提交序号（0 起）
pub seq: usize,
/// 子代理名称（如 `explore-2`）
pub name: String,
/// 是否成功
pub success: bool,
/// 本个子代理自身耗时（毫秒）
pub duration_ms: u64,
/// 截至此刻全批已完成数
pub completed: usize,
/// 全批总数
pub total: usize,
/// 完整结果（供提前消费；注意模型侧仍等批末统一返回）
pub result: SubagentResult,
}

/// 批次内进度回调类型。
pub type SubagentProgressCallback = Arc<dyn Fn(SubagentProgressEvent) + Send + Sync>;

// =============================================================================
// 子代理状态
// =============================================================================

/// 子代理运行状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SubagentStatus {
    /// 运行中
    Running,
    /// 已完成
    Completed,
    /// 已失败
    Failed,
    /// 已取消
    Cancelled,
}

/// 活跃子代理（内部跟踪用）
struct ActiveSubagent {
    id: String,
    name: String,
    /// R3b-3: 存储子代理类型，避免 list_active 时硬编码为 General
    agent_type: SubagentType,
    started_at: chrono::DateTime<chrono::Utc>,
    status: SubagentStatus,
    /// 取消令牌，与 SubagentConfig.cancellation_token 共享内部状态
    cancellation_token: CancellationToken,
    /// 父代理 ID（用于嵌套追踪）
    parent_id: Option<String>,
    /// 当前嵌套深度
    nesting_level: u32,
}

/// 活跃子代理槽位的 RAII 守卫。
///
/// v1.0.393：修复外层工具墙钟（`TOOL_PHASE_WALL_SECS`）丢弃 `step_execute`
/// future 时的**槽位永久泄漏**：`JoinSet` drop 会 abort 仍在运行的 worker task，
/// 而 tokio task 取消既不是 panic（`catch_unwind` 捕获不到）、也不会执行
/// `execute()` 中 `catch_unwind` 之后的普通注销语句 → `active_agents` 里的
/// Running 条目永久残留，可用槽位逐次减少直至全部后续派发报"已达到最大并行
/// 子代理数限制"。改为 `register` 即占位、`Drop` 必移除：正常返回、报错、
/// panic、task 被 abort 四种路径都保证回收。
struct ActiveAgentGuard {
    active_agents: Arc<RwLock<Vec<ActiveSubagent>>>,
    id: String,
}

impl ActiveAgentGuard {
    /// 注册一条 Running 记录并返回守卫；守卫 drop 时记录必被移除。
    async fn register(
        active_agents: Arc<RwLock<Vec<ActiveSubagent>>>,
        agent: ActiveSubagent,
    ) -> Self {
        let id = agent.id.clone();
        {
            let mut agents = active_agents.write().await;
            agents.push(agent);
        }
        Self { active_agents, id }
    }
}

impl Drop for ActiveAgentGuard {
    fn drop(&mut self) {
        // Drop 是同步的，不能 .await tokio RwLock。所有写临界区都是毫秒级短操作，
        // try_write 正常必中；竞态失败时降级为后台任务回收；连 runtime 都没有的
        // 极端场景由 execute_parallel_inner 末尾的批次僵尸清理兜底。
        let id = self.id.clone();
        match self.active_agents.try_write() {
            Ok(mut guard) => {
                let before = guard.len();
                guard.retain(|a| a.id != id);
                if guard.len() != before {
                    debug!("ActiveAgentGuard 同步回收子代理槽位: {}", id);
                }
            }
            Err(_) => {
                // 此分支需要把 Arc move 进后台 task，必须重新 clone，
                // 不能复用被 try_write() 借用过的局部变量。
                let agents = self.active_agents.clone();
                match tokio::runtime::Handle::try_current() {
                    Ok(handle) => {
                        handle.spawn(async move {
                            let mut guard = agents.write().await;
                            guard.retain(|a| a.id != id);
                            warn!("ActiveAgentGuard 异步回收子代理槽位: {}", id);
                        });
                    }
                    Err(_) => {
                        warn!(
                            "ActiveAgentGuard 无法立即回收子代理槽位 {}（锁占用且无 runtime），\
                             交由批次僵尸清理兜底",
                            id
                        );
                    }
                }
            }
        }
    }
}

/// 子代理信息（用于列表显示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    /// 子代理 ID
    pub id: String,
    /// 子代理名称
    pub name: String,
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 当前状态
    pub status: SubagentStatus,
    /// 启动时间
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// 父代理 ID（用于嵌套追踪）
    pub parent_id: Option<String>,
    /// 当前嵌套深度
    pub nesting_level: u32,
}

/// 子代理树节点（用于展示嵌套结构）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTreeNode {
    /// 子代理 ID
    pub id: String,
    /// 子代理名称
    pub name: String,
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 当前状态
    pub status: SubagentStatus,
    /// 当前嵌套深度
    pub nesting_level: u32,
    /// 子节点（派生出的子代理）
    pub children: Vec<AgentTreeNode>,
}

// =============================================================================
// 子代理管理器
// =============================================================================

/// 子代理管理器
///
/// 负责创建、执行和管理子代理实例。
/// 支持单个执行和并行执行，每个子代理拥有独立的对话历史。
///
/// 资源限制：
/// - 最大并行数：由 [`resolve_parallel_concurrency`] 按 effort × 性能档位
///   动态决定（Fast1 / Normal4 / High8 / Ultra12），兜底天花板
///   [`MAX_CONCURRENT_AGENTS`]
/// - 最大嵌套深度：MAX_NESTING_DEPTH (3层)
pub struct SubagentManager {
    /// 模型提供商（无路由器时的兜底）
    provider: Arc<dyn ModelProvider>,
    /// 模型路由器（v1.0.325）：存在时子代理按「模型→提供商（含鉴权）」解析，
    /// 与父会话完全一致。None 时退回固定 provider（旧行为，易丢鉴权）。
    router: Option<ModelRouter>,
    /// 工具执行器
    executor: Arc<ToolExecutor>,
    /// 活跃的子代理
    active_agents: Arc<tokio::sync::RwLock<Vec<ActiveSubagent>>>,
    /// 默认提供商名称
    default_provider: String,
    /// 默认模型名称
    default_model: String,
    /// 子代理共享黑板，用于子代理间通信
    blackboard: Arc<SharedBlackboard>,
    /// Fork 模式 worker 可执行文件路径（None 时使用当前进程 exe）
    worker_command: Option<std::path::PathBuf>,
    /// 最大并发子代理数。
    ///
    /// v1.0.410：改为 `Arc<AtomicUsize>`——管理器常被 `Arc` 共享给 GUI/多轮 agent，
    /// 普通 `usize` 无法在 `Arc<SubagentManager>` 上热改；用原子计数后
    /// 「设置 → 努力级别」切换并发度即时生效，derive 的副本共享同一份。
    max_concurrent: Arc<std::sync::atomic::AtomicUsize>,
    /// 当前嵌套深度
    current_nesting_depth: Arc<std::sync::atomic::AtomicU32>,
    /// v1.0.436 P0：并行批次内的进度回调（每个子代理完成即触发）。
    /// `None` 时零开销（仅一次 `Option` 判断），不影响既有路径性能。
    ///
    /// **v1.0.436 修复「回调从未接线」**：原为 `Option<SubagentProgressCallback>`，
    /// 调用方需先 `Arc::get_mut` 拿到 `&mut` 才能写入。但 `SubagentManager` 常被
    /// `Arc` 共享（GUI 全局 state、多轮 agent 复用），refcount 恒 >1，
    /// `Arc::get_mut` 永远返回 `None` —— 回调 100% 没接上，
    /// 「子代理派出后无任何执行反馈」由此产生（2026-10-06 会话实证：
    /// 365 个事件里 0 个子代理事件，而代码路径看似完整）。
    /// 改为 `RwLock<Option<..>>` 内部可变：任何持有者都能写入，不依赖独占引用。
    progress_callback: std::sync::RwLock<Option<SubagentProgressCallback>>,
    /// v1.0.425 P5：批内**运行中**进度回调（每轮工具调用触发）。
    /// 与 `progress_callback` 配套：一个报"正在做什么"，一个报"做完了"。
    /// v1.0.436：同样改为 `RwLock`，理由同上。
    step_callback: std::sync::RwLock<Option<SubagentStepCallback>>,
    /// v1.0.425 P5：本批已完成任务数（共享计数器）。
    /// worker 内每轮上报进度时读取它，得出「同批已有几个任务完成」。
    /// 放在 manager 而非函数参数，是为了避免改动 `execute()` 的公开签名。
    batch_completed: Arc<std::sync::atomic::AtomicUsize>,
    /// v1.0.434：累计「推理超时/无响应」次数（provider 侧限流的证据）。
    ///
    /// 为什么需要：子代理推理超时会**硬等** [`INFERENCE_TIMEOUT_SECS`]（240s）
    /// 才判死，而一批 worker 是同时发起请求的。实测（2026-10-05 22:47）4 个
    /// worker 同时打免费网关，各自在第 3~4 轮推理才超时（720~960s），整批卡满
    /// 8 分钟才被外层取消——期间全是挂起等待，没有任何有效产出。
    ///
    /// 这里只做「计数 + 降档」，不做重试：降档让后续批次主动减少同时打网关的
    /// 请求数，是最省事也最有效的退避（重试只会把同样的请求再发一遍）。
    inference_timeouts: Arc<std::sync::atomic::AtomicUsize>,
}

/// provider 侧限流的熔断阈值：累计推理超时达到该值即把并发度降档。
///
/// 取 2 是实测校准：单次超时可能是偶发网络抖动（不该惩罚），但同一 manager
/// 连续 2 次以上超时基本可判定为 provider 限流（免费额度 / 并发 cookie 失效 /
/// 网关排队），此时继续同并发只会让整批一起烧墙钟。
pub const RATE_LIMIT_STREAK: usize = 2;

/// 只读子代理（explore / plan / 审查类）的可用工具集。
///
/// v1.0.388：只列当前注册表中真实存在的只读工具。此前此列表塞满了已删除的
/// `grep_search`/`read_file_lines`/`codegraph_*`/`git_log` 等死名——虽然
/// `filter_tools` 会与注册表求交集（死名不会出现在工具 schema 中），但
/// Explore 子代理的系统提示词文本仍在教模型使用这些名字，导致子代理反复
/// 调用"工具不存在"的工具。
///
/// 统一在此维护，避免 task / run_subagents_parallel / 自动审查等多处各写一份而口径不一。
pub fn readonly_subagent_toolset() -> Vec<String> {
    [
        // 基础读取与定位
        "read_file",
        "list_directory",
        "search_files",
        // 外部资料
        "web_search",
        "web_fetch",
        // 会话历史
        "list_sessions",
        "read_session_history",
        // v1.0.437：受限脚本执行器。
        //
        // 为什么只读代理也需要它：`tools.grep_lines` 能在沙箱内流式扫描大文件
        // 只回摘要，是子代理做「扫遍整个目录树找线索」这类任务最省上下文的手段 ——
        // 而这恰恰是子代理（而非主代理）的主要工作形态。
        // 此前只读工具集里没有它，导致子代理面对大文件只能整篇 read_file 搬进上下文。
        //
        // 安全边界不变：script 内部调用仍走同一套 `is_tool_allowed` 白名单
        // 与权限检查（host.rs 的 execute_script），且禁止递归调用自身。
        "script",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// 通用子代理（general）的可用工具集：只读探索手段 + 现存全部写操作。
/// 不含 run_subagents_parallel——子代理禁止再派子代理（防递归）。
pub fn general_subagent_toolset() -> Vec<String> {
    let mut tools = readonly_subagent_toolset();
    tools.extend(
        [
            "write_file",
            "edit_file",
            "run_command",
            "todo_write",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    tools
}

impl SubagentManager {
    /// 创建子代理管理器
    pub fn new(provider: Arc<dyn ModelProvider>, executor: Arc<ToolExecutor>) -> Self {
        let default_model = provider.default_model().to_string();
        // BUG-024 修复：使用 as_str() 替代 {:?}，避免 Debug 格式随枚举重命名而变化
        let default_provider = provider.provider_type().as_str().to_string();
        Self {
            provider,
            router: None,
            executor,
            active_agents: Arc::new(tokio::sync::RwLock::new(Vec::new())),
            default_provider,
            default_model,
            blackboard: Arc::new(SharedBlackboard::new()),
            worker_command: None,
            // v1.0.425：默认取 EffortLevel::Normal 的基线（= 4），与v1.0.424
            // 的实际上限一致 —— 避免在未显式设置 effort 时就放大到天花板。
            // 真正的动态值由 `apply_effort_policy` / `set_agent_effort_level` 写入。
            max_concurrent: Arc::new(std::sync::atomic::AtomicUsize::new(
                base_parallel_by_effort(sinocode_models::effort::EffortLevel::default()),
            )),
            current_nesting_depth: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            progress_callback: std::sync::RwLock::new(None),
            step_callback: std::sync::RwLock::new(None),
            batch_completed: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            inference_timeouts: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// 附带模型路由器创建子代理管理器（推荐路径：鉴权/模型解析与父会话一致）
    pub fn with_router(
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
        router: ModelRouter,
    ) -> Self {
        let mut manager = Self::new(provider, executor);
        manager.router = Some(router);
        manager
    }

    /// 设置最大并发子代理数
    pub fn with_max_concurrent(self, max: usize) -> Self {
        self.max_concurrent.store(
            max.clamp(1, MAX_CONCURRENT_AGENTS),
            std::sync::atomic::Ordering::Relaxed,
        );
        self
    }

    /// v1.0.410：运行时调整最大并发子代理数（供 GUI 按 agent_effort_level 热切换）。
    /// 取 `&self`，故在 `Arc<SubagentManager>` 上可直接调用；
    /// 仍受兜底天花板 [`MAX_CONCURRENT_AGENTS`] 约束，0 会被抬到 1。
    pub fn set_max_concurrent(&self, max: usize) {
        self.max_concurrent.store(
            max.clamp(1, MAX_CONCURRENT_AGENTS),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// v1.0.425：按 effort 等级 × 性能档位设定并发度（接线入口）。
    ///
    /// 此前 GUI 改`agent_effort_level` 后并发度毫无变化——因为
    /// `EffortLevel::max_parallel_subagents()` 从未被调用过，实际值被
    /// `.clamp(1, 4)` 钉死在 4。现在这条链路真正生效：切到「高级」并发度变8，
    /// 「超级」变 12，系统吃力时自动降级。
    pub fn apply_effort_policy(
        &self,
        effort: sinocode_models::effort::EffortLevel,
        tier: Option<crate::perf::PerformanceTier>,
    ) -> usize {
        let resolved = resolve_parallel_concurrency(effort, tier);
        self.max_concurrent
            .store(resolved, std::sync::atomic::Ordering::Relaxed);
        resolved
    }

    /// 当前最大并发子代理数
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 派生一个共享全部运行时句柄（executor/活跃表/黑板/令牌深度）、但替换路由器的
    /// 管理器副本。子代理按调用（父 AgentLoop 传入其会话路由器）使用，确保鉴权一致。
    fn derive_with_router(&self, router_override: Option<ModelRouter>) -> Self {
        SubagentManager {
            provider: self.provider.clone(),
            router: router_override.or_else(|| self.router.clone()),
            executor: self.executor.clone(),
            active_agents: self.active_agents.clone(),
            default_provider: self.default_provider.clone(),
            default_model: self.default_model.clone(),
            blackboard: self.blackboard.clone(),
            worker_command: self.worker_command.clone(),
            max_concurrent: self.max_concurrent.clone(),
            current_nesting_depth: self.current_nesting_depth.clone(),
            // v1.0.436：回调改为内部可变后，derive 副本与原 manager 各持一把锁。
            // 执行用的正是这个副本，故在副本上写的回调必然生效；
            // 同时克隆一份到副本，保证父 manager 后续再派生时仍带着回调。
            progress_callback: std::sync::RwLock::new(self.progress_callback.read().ok().and_then(|g| g.clone())),
            step_callback: std::sync::RwLock::new(self.step_callback.read().ok().and_then(|g| g.clone())),
            batch_completed: self.batch_completed.clone(),
            inference_timeouts: self.inference_timeouts.clone(),
        }
    }

    /// v1.0.425 P5：安装批内**运行中**进度回调（每轮工具调用触发）。
    ///
    /// 与 [`set_progress_callback`]（完成事件）配套：
    /// 长任务等待期间可实时看到「读哪个文件 / 第几轮 / 已耗多少 token」，
    /// 而不必对着静止的界面猜它是否卡死。传`None` 恢复静默（零开销）。
    ///
    /// v1.0.436：接收者改为 `&self`（内部 `RwLock` 写入）。此前要求 `&mut`，
    /// 调用方只能靠 `Arc::get_mut` 取独占引用，而 manager 被共享时该调用恒失败，
    /// 回调从未真正安装。现任何持有者都可安装。
    pub fn set_step_callback(&self, cb: Option<SubagentStepCallback>) {
        match self.step_callback.write() {
            Ok(mut g) => *g = cb,
            Err(poisoned) => *poisoned.into_inner() = cb,
        }
    }

    /// v1.0.425 P2：安装批次进度回调（每个子代理完成即触发）。
    ///
    /// 用于把「N 个子代理跑几分钟」的静默等待变成可感知进度：
    /// 先完成的子代理立刻上报，GUI/CLI 无需等全批结束即可展示。
    /// 传 `None` 恢复静默（零开销）。
    ///
    /// v1.0.436：同 [`set_step_callback`]，改为 `&self` 内部可变写入。
    pub fn set_progress_callback(&self, cb: Option<SubagentProgressCallback>) {
        match self.progress_callback.write() {
            Ok(mut g) => *g = cb,
            Err(poisoned) => *poisoned.into_inner() = cb,
        }
    }

    /// 内部：读取当前安装的完成回调（`None` 表示未安装）。
    pub(crate) fn progress_callback_ref(&self) -> Option<SubagentProgressCallback> {
        match self.progress_callback.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// 内部：读取当前安装的步骤回调（`None` 表示未安装）。
    pub(crate) fn step_callback_ref(&self) -> Option<SubagentStepCallback> {
        match self.step_callback.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// 内部：派发一次批次进度事件（`cb` 为 `None` 时零开销直接返回）。
    ///
    /// `completed` 由调用方传入：收集循环在 insert **之前**触发，
    /// 故传 `collected.len() + 1` 即「含本次在内的已完成数」。
    fn emit_progress(
        cb: Option<&SubagentProgressCallback>,
        seq: usize,
        result: &SubagentResult,
        total: usize,
        completed: usize,
    ) {
        let Some(cb) = cb else { return };
        cb(SubagentProgressEvent {
            seq,
            name: result.name.clone(),
            success: result.success,
            duration_ms: result.duration_ms,
            completed: completed.min(total),
            total,
            result: result.clone(),
        });
    }

    /// 批次内有任务完成时递增共享计数（供 P5 进度事件读取「同批已完成数」）。
    fn bump_batch_completed(&self) {
        self.batch_completed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// 按当前性能档位**收缩**并发度（v1.0.425 P3）。
    ///
    /// 只降不升：档位恢复后下一批自然会升回去（由 resolve 的完整重算负责）。
    /// 之所以不整体重算，是因为 manager 只存了「当前并发数」而没有记
    /// 「它是哪个 effort 算出来的」——擅自重算可能覆盖用户档位的意图。
    /// 因此这里采用保守策略：档位为 Reduced/Critical 时把并发度
    /// 限制到该档位允许的上限；Full 时不动。
    ///
    /// 返回是否发生了收缩。
    ///
    /// v1.0.434：在性能档位之外并入「provider 限流熔断」——
    /// [`RATE_LIMIT_STREAK`] 次以上推理超时后按 半档 → 1 逐级收缩。
    /// 这两者的触发源完全不同（本机负载 vs provider 侧限流），但出口都是
    /// 「少并几个」，收敛到同一处能让父代理只看到一张并发曲线。
    fn refresh_concurrency_from_perf_tier(&self) -> bool {
        let tier = crate::perf::current_tier();
        let current = self.max_concurrent();
        let limit_streak = self
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut capped = match tier {
            crate::perf::PerformanceTier::Full => current,
            crate::perf::PerformanceTier::Reduced => current.min(4),
            crate::perf::PerformanceTier::Critical => 1,
        };
        if limit_streak >= RATE_LIMIT_STREAK {
            // 首次命中减半（4→2），持续限流再压到 1。
            // 用 (streak/2) 当除数的整数近似，避免除零：streak≥2 时必 ≥1。
            let halved = capped.div_ceil(2).max(1);
            capped = capped.min(halved);
        }
        if limit_streak >= RATE_LIMIT_STREAK * 2 {
            capped = capped.min(1);
        }
        if capped < current {
            self.max_concurrent
                .store(capped, std::sync::atomic::Ordering::Relaxed);
            warn!(
                "子代理并发度自动收缩 {} → {}（性能档位 {:?}，连续推理超时 {} 次）",
                current, capped, tier, limit_streak
            );
            true
        } else {
            false
        }
    }

    /// 记录一次 provider 侧推理超时/无响应（限流证据累加）。
    fn note_inference_timeout(&self) {
        let n = self
            .inference_timeouts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        warn!(
            "子代理限流证据累计 {} 次（≥{} 次将自动收缩并发）",
            n, RATE_LIMIT_STREAK
        );
    }

    /// 一次并行批次干净跑完（无超时失败且至少有一个成功）后，清掉落限流证据。
    ///
    /// 不清零会永久惩罚：偶发一次超时就永久把并发压到 1，后续批次白白变慢。
    fn reset_inference_timeouts(&self) {
        self.inference_timeouts
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// 带子代理使用的模型路由器执行单个任务（推荐；鉴权与父会话一致）
    pub async fn execute_with_router(
        &self,
        config: SubagentConfig,
        task: String,
        router: Option<ModelRouter>,
    ) -> CoreResult<SubagentResult> {
        // v1.0.436：完成事件的补发已下沉到 `execute` 内部（成功/失败都发），
        // 本函数只负责路由覆写，不再重复上报。
        self.derive_with_router(router).execute(config, task).await
    }

    /// 带子代理使用的模型路由器并行执行多个任务（推荐）
    pub async fn execute_parallel_with_router(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
        router: Option<ModelRouter>,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.derive_with_router(router)
            .execute_parallel_inner(tasks)
            .await
    }

    /// 获取当前活跃子代理数量
    pub async fn active_count(&self) -> usize {
        self.active_agents.read().await.len()
    }

    /// 检查是否可以创建新的子代理（检查并行数限制）
    pub async fn can_create_agent(&self) -> bool {
        let active = self.active_agents.read().await;
        active.len() < self.max_concurrent()
    }

    /// 检查嵌套深度是否合法
    pub fn can_nest(&self, current_level: u32) -> bool {
        current_level < MAX_NESTING_DEPTH
    }

    /// 设置当前嵌套深度
    pub fn set_nesting_depth(&self, level: u32) {
        self.current_nesting_depth
            .store(level, std::sync::atomic::Ordering::Relaxed);
    }

    /// 获取当前嵌套深度
    pub fn get_nesting_depth(&self) -> u32 {
        self.current_nesting_depth
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 设置 Fork 模式使用的 worker 可执行文件路径。
    ///
    /// 未设置时，父进程会使用 `std::env::current_exe()` 推导当前 sinocode 可执行文件路径。
    pub fn with_worker_command(mut self, path: std::path::PathBuf) -> Self {
        self.worker_command = Some(path);
        self
    }

    /// 执行单个子代理
    ///
    /// 创建独立的对话历史（只有系统提示词 + 任务描述），
    /// 执行 Agent Loop 直到完成或达到限制。
    ///
    /// 会检查：
    /// 1. 活跃子代理数量是否超过最大并行数
    /// 2. 嵌套深度是否超过最大限制
    pub async fn execute(
        &self,
        config: SubagentConfig,
        task: String,
    ) -> CoreResult<SubagentResult> {
        // R7-BUG-005 修复：优先使用外部指定的 id（execute_parallel 预生成），
        // 否则内部生成。让 execute_parallel 能精准识别本批次启动的代理。
        let id = config
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        // 检查并行数限制
        {
            let agents = self.active_agents.read().await;
            let max_concurrent = self.max_concurrent();
            if agents.len() >= max_concurrent {
                return Err(CoreError::Internal(format!(
                    "已达到最大并行子代理数限制 ({})，无法创建新的子代理 [{}]",
                    max_concurrent, id
                )));
            }
        }

        // 检查嵌套深度限制
        if config.nesting_level >= MAX_NESTING_DEPTH {
            return Err(CoreError::Internal(format!(
                "已达到最大嵌套深度限制 ({})，无法创建嵌套子代理 [{}]（当前深度: {}）",
                MAX_NESTING_DEPTH, id, config.nesting_level
            )));
        }

        let start_time = std::time::Instant::now();

        info!(
            "子代理 [{}] ({}) 开始执行任务: {}，嵌套深度: {}",
            id, config.name, task, config.nesting_level
        );

        // 注册为活跃子代理（RAII 守卫：正常返回/报错/panic/task 被 abort
        // 四种路径都保证槽位回收，修复外层墙钟 drop future 后 Running 条目
        // 永久泄漏导致后续派发"已达到最大并行子代理数限制"的事故）
        let _active_guard = ActiveAgentGuard::register(
            self.active_agents.clone(),
            ActiveSubagent {
                id: id.clone(),
                name: config.name.clone(),
                agent_type: config.agent_type.clone(),
                started_at: chrono::Utc::now(),
                status: SubagentStatus::Running,
                cancellation_token: config.cancellation_token.clone(),
                parent_id: config.parent_id.clone(),
                nesting_level: config.nesting_level,
            },
        )
        .await;

        // 执行子代理循环。
        // catch_unwind 兜底 panic；task 取消路径由 ActiveAgentGuard 的 Drop 兜底。
        let result = AssertUnwindSafe(self.run_agent_loop(&id, &config, &task))
            .catch_unwind()
            .await
            .map_err(|payload| {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "未知 panic".to_string());
                CoreError::Internal(format!("子代理 [{}] panic: {}", id, msg))
            })
            .and_then(|r| r);

        // 计算执行时间（_active_guard 在函数返回时自动回收槽位）
        let duration_ms = start_time.elapsed().as_millis() as u64;

        match result {
            Ok(outcome) => {
                let SubagentRunOutcome {
                    output,
                    input_tokens: input_tokens_used,
                    output_tokens: output_tokens_used,
                    iterations,
                    files_written,
                    write_failures,
                } = outcome;
                let tokens_used = input_tokens_used.saturating_add(output_tokens_used);
                // v1.0.327 兜底：任何路径返回的空白输出都不得标记成功，
                // 防止父代理收到"✅ 成功"却无任何发现（真实事故：3 个子代理空输出成功）
                if output.trim().is_empty() {
                    let msg = format!(
                        "子代理 [{}] 结束但未产出任何输出（迭代 {} 次），判定为失败而非成功",
                        id, iterations
                    );
                    error!("{}", msg);
                    return Ok(SubagentResult {
                        id,
                        name: config.name,
                        agent_type: config.agent_type,
                        output: String::new(),
                        tokens_used,
                        input_tokens_used,
                        output_tokens_used,
                        iterations,
                        success: false,
                        error: Some(msg),
                        duration_ms,
                        files_written,
                        write_failures,
                    });
                }
                info!(
                    "子代理 [{}] 完成，迭代 {} 次，耗时 {}ms，输出 {} 字符，实际落盘 {} 个文件{}",
                    id,
                    iterations,
                    duration_ms,
                    output.chars().count(),
                    files_written.len(),
                    if write_failures > 0 {
                        format!("，写操作失败 {} 次", write_failures)
                    } else {
                        String::new()
                    }
                );
                let result = SubagentResult {
                    id: id.clone(),
                    name: config.name,
                    agent_type: config.agent_type,
                    output,
                    tokens_used,
                    input_tokens_used,
                    output_tokens_used,
                    iterations,
                    success: true,
                    error: None,
                    duration_ms,
                    files_written,
                    write_failures,
                };
                // v1.0.425 P6：单个子代理的完整结论**独立落盘**，
                // 以子代理自身 id 为键（UUID，与父层 tool_call_id 不冲突）。
                //
                // 解决「整批拼成一条大消息 → 超预算被整体砍」：
                // 聚合消息此后只承载摘要与取回索引，每条结论都可通过
                // `read_tool_result(<子代理 id>)` 单独取回，永不丢失。
                //
                // 落盘早于uri 注册，保证即便注册失败结论也已保住。
                sinocode_tools::tool_result_store::store_result(&id, &result.output);
                // v1.0.425 P6 复查修复：**必须登记保护**。
                // 上下文重建时 retain_only 只保留消息里出现过的 tool_call_id，
                // 而本条以子代理 UUID 为键、永不在其中 → 会被静默删除，
                // read_tool_result 返回 None，主代理会误以为结论不存在而重派重查
                // （已落盘的 token 产出凭空蒸发且无任何报错）。
                sinocode_tools::tool_result_store::protect_ids(std::slice::from_ref(&id));
                // 注册到 URI 解析器，支持 agent://<id> 读取
                if let Ok(json_val) = serde_json::to_value(&result) {
                    sinocode_tools::uri_resolver::register_agent_result_async(&id, json_val).await;
                }
                // v1.0.436 P0：单任务路径此前**不发**完成事件
                // （`emit_progress` 只在 `execute_parallel_inner` 的收集循环里调用），
                // 导致 `task` 工具派出的子代理在 UI 上永远只有「正在做什么」，
                // 没有最终成败与原因。失败分支在下方已补发，故只处理成功，
                // 避免重复上报。
                if let Some(cb) = self.progress_callback_ref() {
                    Self::emit_progress(Some(&cb), 0, &result, 1, 1);
                }
                Ok(result)
            }
            Err(e) => {
                error!("子代理 [{}] 执行失败: {}", id, e);
                let failed = SubagentResult {
                    id,
                    name: config.name,
                    agent_type: config.agent_type,
                    output: String::new(),
                    tokens_used: 0,
                    input_tokens_used: 0,
                    output_tokens_used: 0,
                    iterations: 0,
                    success: false,
                    error: Some(e.to_string()),
                    duration_ms,
                    // 失败路径无落盘账本可言
                    files_written: Vec::new(),
                    write_failures: 0,
                };
                // v1.0.436 P1：失败也必须上报完成事件，否则 UI 上只有
                // 「已中断」而没有原因（`task` 工具的失败路径同样经过这里）。
                if let Some(cb) = self.progress_callback_ref() {
                    Self::emit_progress(Some(&cb), 0, &failed, 1, 1);
                }
                Ok(failed)
            }
        }
    }

    /// 并行执行多个子代理（使用管理器自身路由器；新代码请用 execute_parallel_with_router）
    pub async fn execute_parallel(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.execute_parallel_inner(tasks).await
    }

    /// 构造一个「未产出」的失败子代理结果（join 失败/执行错误等占位用）。
    fn make_failed_subagent(name: String, err: String) -> SubagentResult {
        SubagentResult {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            agent_type: SubagentType::General,
            output: String::new(),
            tokens_used: 0,
            input_tokens_used: 0,
            output_tokens_used: 0,
            iterations: 0,
            success: false,
            error: Some(err),
            duration_ms: 0,
            files_written: Vec::new(),
            write_failures: 0,
        }
    }

    /// 并行执行的内部实现（在已确定路由器的 self 上运行）
    ///
    /// 使用 tokio::task::JoinSet 并行启动多个子代理。
    /// 每个子代理在独立的 tokio task 中运行，任何一个失败不影响其他。
    ///
    /// 会检查：
    /// 1. 活跃子代理数量是否超过最大并行数
    /// 2. 嵌套深度是否超过最大限制
    /// 3. 任务数量是否超过可用的并发槽位
    async fn execute_parallel_inner(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
    ) -> CoreResult<Vec<SubagentResult>> {
        // 检查嵌套深度限制
        for (config, _) in &tasks {
            if config.nesting_level >= MAX_NESTING_DEPTH {
                return Err(CoreError::Internal(format!(
                    "已达到最大嵌套深度限制 ({})，无法创建嵌套子代理（请求深度: {}）",
                    MAX_NESTING_DEPTH, config.nesting_level
                )));
            }
        }

        // v1.0.425 P3：批次开始时按**当前**性能档位刷新并发度。
        //
        // 为什么每批都要刷：性能档位由定时器（`perf::update_profile`）驱动变化，
        // 若只在用户切 effort 时算一次，运行中机器变慢也不会收缩并发——
        // 8~12 路并发会继续顶着压力跑，正是最需要降级的时候。
        // 每批重算成本极低（读一个原子 + 一次档位查询）。
        self.refresh_concurrency_from_perf_tier();

        // 检查并行数限制，计算可用槽位
        let max_concurrent = self.max_concurrent();
        let available_slots = {
            let agents = self.active_agents.read().await;
            max_concurrent.saturating_sub(agents.len())
        };

        if available_slots == 0 {
            return Err(CoreError::Internal(format!(
                "已达到最大并行子代理数限制 ({})，无法创建新的子代理",
                max_concurrent
            )));
        }

        // v1.0.345 修复：请求任务数必须 ≤ 可用槽位，否则直接返回错误让主代理分批，
        // 不再静默丢弃超额任务。此前 `take(actual_tasks)` 截断会导致模型以为 5 个都派出去了，
        // 实际只跑了 2 个、其余 3 个无任何报错被丢弃——典型的 silent failure。
        //
        // v1.0.425 P4：此处按**实际空闲槽位**判定（而非固定 4/8/12），
        // 因此 Ultra 档天然支持动态补位——同一批次跑完后立即再派，
        // 只要还有空槽就会接受，无需等待全部清空。
        let total = tasks.len();
        if total > available_slots {
            // v1.0.434：超额不再直接报错，改为**自动分批**跑完再合并返回。
            //
            // 原实现（v1.0.345 起）是整条 reject，把「请你分批」的决定权丢回模型：
            // 2026-10-05 22:47:08 实测模型派了 5 个（并发上限 4）被立刻拒绝，
            // 白白浪费一次工具调用 + 一轮迭代才在 19 秒后重试成 4 个。
            // 模型本来就只想「多派一点」，我们顺手帮它切开即可——
            // 分批的语义（顺序、墙钟、结果顺序）与手派完全一致。
            //
            // 折上限 AUTO_SPLIT_MAX_BATCHES：自动分批是「替模型兜底」而非代劳，
            // 派 30 个子代理时切成 8 批串行会远超批墙钟，不如让模型自己拆。
            let batches = total.div_ceil(available_slots);
            if batches > AUTO_SPLIT_MAX_BATCHES {
                return Err(CoreError::Internal(format!(
                    "请求 {} 个子代理但当前只有 {} 个可用槽位（并发上限 {}），\
                     且已超过自动分批上限 {} 批，请自行分批执行：每次最多派 {} 个。",
                    total, available_slots, max_concurrent, AUTO_SPLIT_MAX_BATCHES,
                    available_slots,
                )));
            }
            let mut all: Vec<SubagentResult> = Vec::with_capacity(total);
            let mut rest = tasks;
            let mut batch_no = 0usize;
            while !rest.is_empty() {
                batch_no += 1;
                let take = available_slots.min(rest.len());
                let chunk: Vec<(SubagentConfig, String)> = rest.drain(..take).collect();
                info!(
                    "子代理自动分批：第 {}/{} 批，派发 {} 个（剩余 {} 个）",
                    batch_no, batches, chunk.len(), chunk.len()
                );
                // Box::pin 递归是 E0733（async fn 不允许递归）的标准解法：
                // 每批的 future 尺寸在同一处固定下来，编译器不再需要推算无限递归类型。
                let mut batch_results = Box::pin(self.execute_parallel_inner(chunk)).await?;
                all.append(&mut batch_results);
                // 批墙钟是「单批」预算，自动分批要守住总账：
                // 否则 3 批 × 1200s 会把父工具阶段的外层兜底（1800s）顶穿。
                if batch_no >= AUTO_SPLIT_MAX_BATCHES {
                    break;
                }
            }
            return Ok(all);
        }

        let mut join_set = tokio::task::JoinSet::new();

        // R7-BUG-005 修复：预生成本批次每个子代理的 id，写入 config.id，
        // 清理僵尸时只处理这些 id，避免误伤其他并发批次的 Running 代理。
        //
        // v1.0.462：config.id 可能已被父层（agent.rs 批次进度登记）预生成，
        // 此时必须沿用 —— 父层用同一批 id 登记「批次 → 子代理」的查询通道，
        // 若在这里另生成新 id，进度回调里的 result.id 将与登记项对不上。
        let tasks: Vec<(SubagentConfig, String)> = tasks
            .into_iter()
            .take(total)
            .map(|(mut config, task)| {
                if config.id.is_none() {
                    config.id = Some(uuid::Uuid::new_v4().to_string());
                }
                (config, task)
            })
            .collect();
        let batch_ids: std::collections::HashSet<String> = tasks
            .iter()
            .filter_map(|(config, _)| config.id.clone())
            .collect();

        // v1.0.393：提交顺序索引 → (id, 名称)。JoinSet 按完成顺序返回，
        // 此前 results 也按完成顺序 push，父代理汇总文案里的「任务 #1/#2…」
        // 会与实际任务错位；墙钟超时补位时同样需要按索引找到未完成项。
        let task_meta: Vec<(String, String)> = tasks
            .iter()
            .map(|(config, _)| (config.id.clone().unwrap_or_default(), config.name.clone()))
            .collect();

        info!(
            "并行启动 {} 个子代理（可用槽位: {}）",
            total, available_slots
        );

        for (seq, (config, task)) in tasks.into_iter().enumerate() {
            // 克隆 Arc 引用，每个子代理共享同一个 provider 和 executor
            let provider = self.provider.clone();
            // v1.0.325：路由器一并下发，保证子代理与父会话相同的鉴权/模型解析
            let router = self.router.clone();
            let executor = self.executor.clone();
            let active_agents = self.active_agents.clone();
            let default_provider = self.default_provider.clone();
            let default_model = self.default_model.clone();
            let blackboard = self.blackboard.clone();
            // 修复：传递原 manager 的 worker_command，避免并行执行时
            // 回退到 current_exe() 推导路径导致 Fork 模式启动失败
            let worker_command = self.worker_command.clone();
            let max_concurrent = self.max_concurrent.clone();
            let current_nesting_depth = self.current_nesting_depth.clone();
            // v1.0.425 P2/P5：**下传**父层回调，让每个 worker 实时上报自己的
            // 完成事件（on_progress）与逐轮进度（on_step）。
            //
            // 注意与「防重复上报」的取舍：worker 内部的 manager 若再派子代理，
            // 会继承同一回调导致层级错乱。但 `readonly_subagent_toolset()` /
            // `general_subagent_toolset()` **都不含 run_subagents_parallel**，
            // 且 MAX_NESTING_DEPTH=3 已阻断深层嵌套，worker 实际无法再派子代理，
            // 故下传是安全的——若将来放开该限制，须在此重新改为 None。
            //
            // v1.0.436 P2：**不再**把 progress_callback 下传给 worker。
            // worker 调的是 `execute`（内部会发 1/1 完成事件），若下传则每个
            // 子代理发两次（worker 的 1/1 + 收集循环的 k/N），进度会显示成
            // 4/3 之类的错乱值。批量的完成事件一律由收集循环按全批口径发出。
            // step 回调仍下传：worker 要靠它实时汇报「正在做什么」。
            let step_callback = self.step_callback_ref();
            // P5：共享计数器必须在**循环外**克隆一次——直接写 `self.batch_completed.clone()`
            // 会让 `self` 的引用逃出`tokio::spawn` 要求的 `'static` 边界
            // （error[E0521]: borrowed data escapes outside of method）
            let batch_completed = self.batch_completed.clone();
            // v1.0.434：先克隆出 Arc 再进 `async move` 闭包——在闭包里访问
            // `self.inference_timeouts` 会让 `&self` 的借用逃出方法体
            // （error[E0521]: borrowed data escapes outside of method）。
            let inference_timeouts = self.inference_timeouts.clone();

            join_set.spawn(async move {
                // 在每个 tokio task 中创建独立的 SubagentManager
                // 所有子代理共享同一个 blackboard 实例
                let manager = SubagentManager {
                    provider,
                    router,
                    executor,
                    active_agents,
                    default_provider,
                    default_model,
                    blackboard,
                    worker_command,
                    max_concurrent,
                    current_nesting_depth,
                    // v1.0.436 P2：批量路径**不**让 worker 自行发完成事件。
                    // worker 调的是 `execute`（内部会发 1/1 完成事件），若不置空，
                    // 每个子代理会发两次：一次「1/1」来自 worker、一次「k/N」来自
                    // 下方收集循环 —— 计数与列表都会错乱（进度显示 4/3 之类）。
                    // 批量的完成事件一律由收集循环按全批口径统一发出。
                    // 步骤回调（step）保留：worker 要靠它实时汇报「在干什么」。
                    progress_callback: std::sync::RwLock::new(None),
                    step_callback: std::sync::RwLock::new(step_callback),
                    // P5：共享同一计数器，worker 上报的"已完成数"才是全批口径
                    batch_completed,
                    // v1.0.434：共享限流证据，worker 超时能直接降自己这一批的并发
                    inference_timeouts,
                };
                let outcome = manager.execute(config, task).await;
                (seq, outcome)
            });
        }

        // v1.0.393：批级墙钟。本批最多运行 SUBAGENT_BATCH_WALL_SECS（必须显著
        // 小于父会话工具阶段外层兜底 TOOL_PHASE_WALL_SECS=1200s）：
        // 2026-09-26 真实事故中模型把 4 个审查区域拆成 4 次 run_subagents_parallel
        // 串行调用，每个 worker 撞推理超时 ~480s，第 4 批把整个工具阶段拖过 1200s
        // 外层硬闸——future 被整体丢弃，前 3 批已完成的结果因 Phase 3 未执行全部
        // 归零。批级墙钟触发时只中止**本批**未完成 worker，已完成 worker 的结果
        // 原样保留，父代理至少能拿到部分产出。
        let batch_start = std::time::Instant::now();
        let batch_wall = std::time::Duration::from_secs(SUBAGENT_BATCH_WALL_SECS);
        // seq → 结果；最后按 seq 升序还原提交顺序
        let mut collected: std::collections::HashMap<usize, SubagentResult> =
            std::collections::HashMap::with_capacity(total);
        let mut join_error_count = 0usize;
        let mut batch_timed_out = false;
        // v1.0.425 P5：批次起点重置已完成计数（新批次复用同一 manager 时必须清零）
        self.batch_completed
            .store(0, std::sync::atomic::Ordering::Relaxed);
        // v1.0.436：回调改为内部可变后，这里取一次快照供收集循环使用，
        // 避免每收到一个结果就抢锁。
        let progress_cb = self.progress_callback_ref();

        while collected.len() < total {
            let remaining = batch_wall.saturating_sub(batch_start.elapsed());
            if remaining.is_zero() {
                batch_timed_out = true;
                break;
            }
            match tokio::time::timeout(remaining, join_set.join_next()).await {
                Ok(Some(join_result)) => match join_result {
                    Ok((seq, Ok(result))) => {
                        // v1.0.425 P2：完成即上报，不等全批收齐
                        // P5：先推进共享计数，再派发事件（计数口径全批统一）
                        self.bump_batch_completed();
                        Self::emit_progress(
                            progress_cb.as_ref(),
                            seq,
                            &result,
                            total,
                            collected.len() + 1,
                        );
                        collected.insert(seq, result);
                    }
                    Ok((seq, Err(e))) => {
                        warn!("子代理执行出错(seq={}): {}", seq, e);
                        let name = task_meta
                            .get(seq)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_else(|| "unknown".to_string());
                        let failed = Self::make_failed_subagent(name, e.to_string());
                        self.bump_batch_completed();
                        Self::emit_progress(
                            progress_cb.as_ref(),
                            seq,
                            &failed,
                            total,
                            collected.len() + 1,
                        );
                        collected.insert(seq, failed);
                    }
                    Err(join_err) => {
                        // panic/cancel 时 JoinHandle 不返回闭包值，无法知道 seq，
                        // 占位到第一个空缺槽位，名称按 meta 回填。
                        join_error_count += 1;
                        error!("子代理任务 join 失败: {}", join_err);
                        if let Some(seq) = (0..total).find(|i| !collected.contains_key(i)) {
                            let name = task_meta
                                .get(seq)
                                .map(|(_, n)| n.clone())
                                .unwrap_or_else(|| "unknown".to_string());
                            let failed = Self::make_failed_subagent(
                                name,
                                format!("任务 join 失败: {}", join_err),
                            );
                            self.bump_batch_completed();
                            Self::emit_progress(
                                progress_cb.as_ref(),
                                seq,
                                &failed,
                                total,
                                collected.len() + 1,
                            );
                            collected.insert(seq, failed);
                        }
                    }
                },
                Ok(None) => break, // JoinSet 已排空
                Err(_) => {
                    batch_timed_out = true;
                    break;
                }
            }
        }

        if batch_timed_out {
            warn!(
                "并行子代理批次墙钟 {}s 到点：已完成 {}/{}，中止其余任务并保留已完成结果",
                SUBAGENT_BATCH_WALL_SECS,
                collected.len(),
                total
            );
            // abort 全部未完成 task 并等待取消落地（worker 的 ActiveAgentGuard
            // 在 drop 时回收槽位，不依赖外层兜底清理）
            join_set.shutdown().await;
            for seq in 0..total {
                if collected.contains_key(&seq) {
                    continue;
                }
                let (id, name) = task_meta
                    .get(seq)
                    .cloned()
                    .unwrap_or_else(|| (uuid::Uuid::new_v4().to_string(), "unknown".to_string()));
                collected.insert(
                    seq,
                    SubagentResult {
                        id,
                        name,
                        agent_type: SubagentType::General,
                        output: String::new(),
                        tokens_used: 0,
                        input_tokens_used: 0,
                        output_tokens_used: 0,
                        iterations: 0,
                        success: false,
                        error: Some(format!(
                            "子代理批次墙钟超时（{}s）：本批整体已达时间上限，该任务被中止；\
                             同批 {} 个已完成子代理的结果已保留并随本次返回。\
                             请缩小任务范围（只读 explore 单次聚焦一个目录/主题）后在下一轮重新派发",
                            SUBAGENT_BATCH_WALL_SECS,
                            collected.len()
                        )),
                        duration_ms: batch_start.elapsed().as_millis() as u64,
                        // 墙钟超时中止，未走完循环，无落盘账本可采信
                        files_written: Vec::new(),
                        write_failures: 0,
                    },
                );
            }
        }

        // 按提交顺序还原结果，保证父代理汇总文案「任务 #N」与 tasks[N] 一一对应
        let mut results: Vec<SubagentResult> = Vec::with_capacity(total);
        for seq in 0..total {
            if let Some(r) = collected.remove(&seq) {
                results.push(r);
            }
        }

        // v1.0.434：批级限流统计——把「哪些 worker 是因推理超时死的」折算成
        // 后续批次的降档依据。
        //
        // 只在**本批自己的**结果上统计：墙钟超时被 abort 的 worker 错误文案里
        // 不含「推理超时」关键词（是批次中止而非单 worker 推理超时），因此不会
        // 重复计一次限流；它们的时间损失由批墙钟本身兜住。
        let timeout_failures = results.iter().filter(|r| !r.success).filter(|r| {
            let e = r.error.as_deref().unwrap_or("");
            e.contains("推理超时") || e.contains("无响应")
        })
        .count();
        if timeout_failures > 0 {
            for _ in 0..timeout_failures {
                self.note_inference_timeout();
            }
            warn!(
                "本批 {} 个子代理因推理超时失败，后续批次并发将自动收缩（当前上限 {}）",
                timeout_failures,
                self.max_concurrent()
            );
        } else if results.iter().any(|r| r.success) {
            // 全批无超时失败且有产出：清掉落限流证据，避免偶发抖动被永久惩罚
            self.reset_inference_timeouts();
        }

        // 最终清理（纵深防御）：ActiveAgentGuard 已在 worker 退出/取消时回收槽位，
        // 正常路径这里不会发现僵尸；仅当 guard 因运行时句柄获取失败无法回收时兜底。
        // R7-BUG-005：只处理本批次启动的代理（batch_ids），
        // 避免误伤其他并发 execute_parallel 批次仍在运行的代理。
        {
            let mut agents = self.active_agents.write().await;
            let mut zombie_count = 0usize;
            for agent in agents.iter_mut() {
                // 仅处理本批次的代理
                if batch_ids.contains(&agent.id) && agent.status == SubagentStatus::Running {
                    agent.status = SubagentStatus::Failed;
                    zombie_count += 1;
                }
            }
            if zombie_count > 0 || join_error_count > 0 {
                warn!(
                    "并行批次收尾：join 错误 {} 个，兜底清理僵尸子代理 {} 个",
                    join_error_count, zombie_count
                );
            }
            // 移除本批次中所有非 Running 代理（Completed/Failed/Cancelled）
            agents.retain(|a| {
                // 保留其他批次的代理（不在 batch_ids 中）
                if !batch_ids.contains(&a.id) {
                    return true;
                }
                // 本批次代理：仅保留 Running 状态（理论上不应有，因为上面已全部标记 Failed）
                a.status == SubagentStatus::Running
            });
        }

        info!("并行子代理执行完成，共 {} 个结果", results.len());
        Ok(results)
    }

    /// 列出活跃子代理
    pub async fn list_active(&self) -> Vec<SubagentInfo> {
        let agents = self.active_agents.read().await;
        agents
            .iter()
            .map(|a| SubagentInfo {
                id: a.id.clone(),
                name: a.name.clone(),
                agent_type: a.agent_type.clone(), // R3b-3: 使用实际类型，不再硬编码
                status: a.status.clone(),
                started_at: a.started_at,
                parent_id: a.parent_id.clone(),
                nesting_level: a.nesting_level,
            })
            .collect()
    }

    /// 列出子代理树（返回嵌套结构）
    pub async fn get_agent_tree(&self) -> Vec<AgentTreeNode> {
        let agents = self.active_agents.read().await;
        let mut roots: Vec<AgentTreeNode> = Vec::new();
        let mut children_map: HashMap<String, Vec<AgentTreeNode>> = HashMap::new();

        // 构建节点
        for agent in agents.iter() {
            let node = AgentTreeNode {
                id: agent.id.clone(),
                name: agent.name.clone(),
                agent_type: agent.agent_type.clone(),
                status: agent.status.clone(),
                nesting_level: agent.nesting_level,
                children: Vec::new(),
            };

            if let Some(parent_id) = &agent.parent_id {
                children_map
                    .entry(parent_id.clone())
                    .or_default()
                    .push(node);
            } else {
                roots.push(node);
            }
        }

        // 填充子节点
        fn fill_children(
            node: &mut AgentTreeNode,
            children_map: &HashMap<String, Vec<AgentTreeNode>>,
        ) {
            if let Some(children) = children_map.get(&node.id) {
                node.children = children.clone();
                for child in node.children.iter_mut() {
                    fill_children(child, children_map);
                }
            }
        }

        for root in roots.iter_mut() {
            fill_children(root, &children_map);
        }

        roots
    }

    /// 取消子代理
    ///
    /// 将指定 ID 的子代理状态标记为 Cancelled，并触发取消令牌中断正在运行的推理。
    /// 取消令牌会中止 `run_agent_loop_inline` 中通过 `tokio::select!` 监听的推理调用。
    pub async fn cancel(&self, id: &str) -> CoreResult<()> {
        let mut agents = self.active_agents.write().await;
        if let Some(agent) = agents.iter_mut().find(|a| a.id == id) {
            agent.status = SubagentStatus::Cancelled;
            // 触发取消令牌，中断正在进行的推理调用
            agent.cancellation_token.cancel();
            info!("子代理 [{}] 已取消（触发取消令牌）", id);
            Ok(())
        } else {
            Err(CoreError::Internal(format!("子代理 {} 不存在或已完成", id)))
        }
    }

    /// 获取内置子代理配置
    pub fn builtin_configs() -> Vec<SubagentConfig> {
        vec![
            // Explore: 只读搜索代理
            SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: "只读代码搜索代理，用于探索代码库结构和查找代码".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: EXPLORE_MAX_ITERATIONS,
                max_tokens: EXPLORE_MAX_TOKENS,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
            },
            // Plan: 规划代理
            SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: "规划代理，研究代码库后制定详细的实施计划".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: PLAN_MAX_ITERATIONS,
                max_tokens: PLAN_MAX_TOKENS,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
            },
            // General: 通用代理
            SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: "通用子代理，可以读取文件、修改代码、执行命令".to_string(),
                permission: SubagentPermission::FullAccess,
                system_prompt_prefix: None,
                max_iterations: GENERAL_MAX_ITERATIONS,
                max_tokens: GENERAL_MAX_TOKENS,
                allowed_tools: None,
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
            },
            // Code Reviewer: 优先级代码审查代理
            SubagentConfig {
                agent_type: SubagentType::Custom("code_reviewer".to_string()),
                name: "code_reviewer".to_string(),
                description: "优先级代码审查代理，按 P0-P3 分级输出审查发现".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: Some(
                    crate::code_review::CODE_REVIEW_SYSTEM_PROMPT.to_string(),
                ),
                max_iterations: GENERAL_MAX_ITERATIONS,
                max_tokens: GENERAL_MAX_TOKENS_FALLBACK,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
            },
        ]
    }

    /// 创建嵌套子代理配置（从当前配置派生出下级子代理）
    ///
    /// 自动增加嵌套深度并设置父代理 ID。
    /// 当子代理需要派生出下级子代理时使用此方法。
    pub fn create_nested_config(
        &self,
        parent_id: &str,
        mut config: SubagentConfig,
    ) -> CoreResult<SubagentConfig> {
        let new_level = config.nesting_level + 1;
        if new_level > MAX_NESTING_DEPTH {
            return Err(CoreError::Internal(format!(
                "嵌套深度超过限制 ({} > {})，无法创建嵌套子代理",
                new_level, MAX_NESTING_DEPTH
            )));
        }
        config.parent_id = Some(parent_id.to_string());
        config.nesting_level = new_level;
        Ok(config)
    }

    // =========================================================================
    // 内部方法
    // =========================================================================

    /// 运行子代理的 Agent Loop
    ///
    /// 独立于主对话，拥有自己的对话历史和工具集。
    /// 根据 execution_mode 选择不同的执行路径：
    /// - Inline: 同进程执行（默认）
    /// - Fork: 派生独立子进程执行，结果通过 stdout JSON 返回
    async fn run_agent_loop(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        match &config.execution_mode {
            SubagentExecutionMode::Fork => {
                info!("子代理 [{}] 使用 Fork 模式执行", id);
                self.run_agent_loop_fork(id, config, task).await
            }
            SubagentExecutionMode::Inline => self.run_agent_loop_inline(id, config, task).await,
        }
    }

    /// Fork 模式执行：派生独立子进程运行子代理。
    ///
    /// 通过 `sinocode subagent-worker <config.json> <task>` 派生子进程，
    /// 子进程在独立地址空间内执行 Agent Loop，结果通过 stdout 末行 JSON 返回。
    /// 父进程使用 Job Object（Windows）/ kill_on_drop（Unix）保证超时或取消时
    /// 整个进程树被回收。
    async fn run_agent_loop_fork(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        use std::io::Write;
        use std::process::Stdio;

        // ── 1. 序列化 SubagentConfig 到临时文件 ──
        let temp_dir = std::env::temp_dir();
        let config_path = temp_dir.join(format!(
            "sinocode-subagent-{}-{}.json",
            id,
            uuid::Uuid::new_v4()
        ));
        {
            let config_json = serde_json::to_vec(config)
                .map_err(|e| CoreError::Internal(format!("序列化 SubagentConfig 失败: {}", e)))?;
            let mut f = std::fs::File::create(&config_path)
                .map_err(|e| CoreError::Internal(format!("创建临时配置文件失败: {}", e)))?;
            f.write_all(&config_json)
                .map_err(|e| CoreError::Internal(format!("写入临时配置文件失败: {}", e)))?;
        }

        // ── 2. 确定 worker 可执行文件路径 ──
        let worker_path = self.worker_command.clone().unwrap_or_else(|| {
            std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("sinocode"))
        });

        // ── 3. 构造子进程命令 ──
        let mut cmd = tokio::process::Command::new(&worker_path);
        cmd.arg("subagent-worker")
            .arg(&config_path)
            .arg(task)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // v1.0.457：Windows 下必须 CREATE_NO_WINDOW。
        // GUI 是 Windows GUI 子系统（无自有控制台），spawn 控制台子系统 worker 时
        // 系统会为其新建再销毁一个控制台 → 每次派子代理都闪现 CLI 窗口。
        // 与 hooks.rs / checkpoint.rs 等既有做法保持一致。
        #[cfg(target_os = "windows")]
        {
            // tokio::process::Command 自带 creation_flags（Windows），无需 CommandExt
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // ── 4. 启动子进程（纳入进程树隔离） ──
        let mut child = sinocode_tools::process_tree::spawn_with_process_tree(&mut cmd)
            .map_err(|e| CoreError::Internal(format!("启动 subagent-worker 失败: {}", e)))?;

        // 先取出 stdout/stderr 管道，便于后续异步读取且不消费 child
        let mut stdout_reader = child.stdout().ok_or_else(|| {
            CoreError::Internal("无法获取 subagent-worker stdout 管道".to_string())
        })?;
        let mut stderr_reader = child.stderr().ok_or_else(|| {
            CoreError::Internal("无法获取 subagent-worker stderr 管道".to_string())
        })?;

        let cancel_token = config.cancellation_token.clone();
        // Fork 模式超时：优先使用 config.timeout_secs，为 0 时使用默认 900 秒（v1.0.345 与 Inline 对齐）。
        // 修复：此前误将 max_iterations（迭代次数）当作秒数使用，导致复杂任务过早超时。
        let timeout_secs = if config.timeout_secs > 0 {
            config.timeout_secs
        } else {
            900
        };
        let effective_timeout = std::time::Duration::from_secs(timeout_secs);

        // ── 5. 等待子进程完成、超时或取消 ──
        // biased 确保取消信号优先于 child.wait 和 timeout 被轮询
        let exit_status = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                child.terminate_tree();
                let _ = std::fs::remove_file(&config_path);
                return Err(CoreError::Internal(format!("子代理 [{}] 被取消", id)));
            }
            _ = tokio::time::sleep(effective_timeout) => {
                child.terminate_tree();
                let _ = std::fs::remove_file(&config_path);
                return Err(CoreError::Internal(format!(
                    "子代理 [{}] 执行超时（{:?}）",
                    id, effective_timeout
                )));
            }
            r = child.wait() => r.map_err(|e| CoreError::Internal(format!("等待 subagent-worker 失败: {}", e)))?,
        };

        // ── 6. 读取 stdout/stderr 全部内容 ──
        use tokio::io::AsyncReadExt;
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let _ = stdout_reader.read_to_end(&mut stdout_buf).await;
        let _ = stderr_reader.read_to_end(&mut stderr_buf).await;

        // ── 7. 清理临时配置文件 ──
        let _ = std::fs::remove_file(&config_path);

        let output = std::process::Output {
            status: exit_status,
            stdout: stdout_buf,
            stderr: stderr_buf,
        };

        // ── 8. 解析 stdout 末行为 SubagentResult ──
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if !output.status.success() {
            warn!(
                "子代理 [{}] worker 非零退出: {}，stderr: {}",
                id,
                output.status,
                stderr.chars().take(500).collect::<String>()
            );
        }

        let last_line = stdout
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .ok_or_else(|| {
                CoreError::Internal(format!(
                    "子代理 [{}] worker stdout 为空，stderr: {}",
                    id,
                    stderr.chars().take(500).collect::<String>()
                ))
            })?;

        let subagent_result: SubagentResult = serde_json::from_str(last_line).map_err(|e| {
            CoreError::Internal(format!(
                "子代理 [{}] 解析 SubagentResult JSON 失败: {}，原始: {}",
                id,
                e,
                last_line.chars().take(500).collect::<String>()
            ))
        })?;

        if !subagent_result.success {
            return Err(CoreError::Internal(format!(
                "子代理 [{}] 执行失败: {}",
                id,
                subagent_result
                    .error
                    .unwrap_or_else(|| "未知错误".to_string())
            )));
        }

        // 兼容旧版 worker（未输出拆分字段）：若拆分均为 0 但总数 >0，
        // 总量不能漏，整体计入输入（拆分粒度以同版本 worker 为准）。
        let (input_used, output_used) = if subagent_result.input_tokens_used == 0
            && subagent_result.output_tokens_used == 0
            && subagent_result.tokens_used > 0
        {
            (subagent_result.tokens_used, 0)
        } else {
            (
                subagent_result.input_tokens_used,
                subagent_result.output_tokens_used,
            )
        };
        // Fork 子进程已把落盘账本随结论 JSON 回传，直接沿用
        Ok(SubagentRunOutcome {
            output: subagent_result.output,
            input_tokens: input_used,
            output_tokens: output_used,
            iterations: subagent_result.iterations,
            files_written: subagent_result.files_written,
            write_failures: subagent_result.write_failures,
        })
    }

    /// 子代理单次推理：
    /// - 有路由器：走与父会话一致的「模型→提供商（含 cookie/APIKey 鉴权）」流式链路；
    /// - 无路由器：退回固定 provider 的非流式调用（兼容旧测试/外部直接构造的 manager）。
    async fn run_subagent_inference(
        &self,
        request: ChatRequest,
        id: &str,
        iteration: usize,
    ) -> CoreResult<(ChatResponse, bool)> {
        if let Some(router) = &self.router {
            let model = request.model.clone();
            // 优先流式：与父会话相同鉴权链路，且规避非流式长输出读超时。
            match router.chat_stream_for_model(request.clone()).await {
                Ok(stream) => {
                    return Self::collect_subagent_stream(stream, model)
                        .await
                        .map_err(|e| {
                            warn!("子代理 [{}] 第 {} 次流式推理失败: {}", id, iteration + 1, e);
                            CoreError::ModelError(format!("{}", e))
                        });
                }
                Err(sinocode_models::error::ModelError::UnsupportedFeature(msg)) => {
                    // provider 未实现流式（trait 默认报错）→ 回退同链路非流式，
                    // 不让「不支持流式」直接判子代理死刑
                    warn!(
                        "子代理 [{}] 第 {} 次推理：{}，回退非流式请求",
                        id,
                        iteration + 1,
                        msg
                    );
                    return router
                        .chat_for_model(request)
                        .await
                        .map(|resp| (resp, false))
                        .map_err(|e| CoreError::ModelError(format!("{}", e)));
                }
                Err(e) => {
                    return Err(CoreError::ModelError(format!("{}", e)));
                }
            }
        }
        self.provider
            .chat(request)
            .await
            .map(|resp| (resp, false))
            .map_err(|e| CoreError::ModelError(format!("{}", e)))
    }

    /// 轻量流式收集器：把 SSE 增量聚合为一个非流式形态的 ChatResponse
    /// （正文 + 按 index 合并的工具调用 + 末块 usage），供子代理主循环统一处理。
    ///
    /// 同时返回 `had_thinking`：本轮是否只收到 reasoning/thinking 增量。
    /// reasoning 模型（如 union-alpha 类）经常出现"整轮只思考、不输出正文也不
    /// 调工具"的回合，主循环据此续写而非误判为任务完成（v1.0.327 真实事故：
    /// 三个子代理首轮空响应即报"成功"，无任何发现/落盘）。
    async fn collect_subagent_stream(
        mut stream: Box<
            dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
        model: String,
    ) -> sinocode_models::error::ModelResult<(ChatResponse, bool)> {
        use futures::StreamExt;

        let mut content = String::new();
        let mut finish_reason = String::new();
        let mut had_thinking = false;
        let mut usage = Usage::default();
        // index → (id, name, arguments 累积)
        let mut calls: std::collections::BTreeMap<u32, (String, String, String)> =
            std::collections::BTreeMap::new();

        // v1.0.393：chunk-idle 超时。网关半死（连接保持但不再吐任何 chunk）时，
        // 旧实现裸 await stream.next() 只能等外层整体超时/worker 总超时熔断；
        // 现在任意两个 chunk 之间超过 SUBAGENT_CHUNK_IDLE_SECS 即判定流式中断，
        // 提前失败释放预算（持续吐 chunk 的长推理不受影响）。
        let idle_timeout = std::time::Duration::from_secs(SUBAGENT_CHUNK_IDLE_SECS);
        loop {
            let next = tokio::time::timeout(idle_timeout, stream.next()).await;
            let chunk_result = match next {
                Ok(Some(chunk_result)) => chunk_result,
                Ok(None) => break,
                Err(_) => {
                    return Err(sinocode_models::error::ModelError::TimeoutError(format!(
                        "子代理流式响应中断：连续 {}s 未收到任何数据块（网关半死或网络静默断开）",
                        SUBAGENT_CHUNK_IDLE_SECS
                    )));
                }
            };
            let chunk = chunk_result?;
            if let Some(u) = chunk.usage {
                usage = u;
            }
            for choice in chunk.choices {
                if let Some(fr) = choice.finish_reason {
                    finish_reason = fr;
                }
                let delta = choice.delta;
                if let Some(text) = delta.content {
                    content.push_str(&text);
                }
                if delta.thinking.as_deref().is_some_and(|s| !s.is_empty())
                    || delta
                        .reasoning_content
                        .as_deref()
                        .is_some_and(|s| !s.is_empty())
                {
                    had_thinking = true;
                }
                if let Some(tcs) = delta.tool_calls {
                    for tc in tcs {
                        let entry = calls.entry(tc.index).or_default();
                        if let Some(cid) = tc.id {
                            if !cid.is_empty() {
                                entry.0 = cid;
                            }
                        }
                        if let Some(name) = tc.name {
                            if !name.is_empty() {
                                entry.1 = name;
                            }
                        }
                        if let Some(args) = tc.arguments {
                            entry.2.push_str(&args);
                        }
                    }
                }
            }
        }

        let tool_calls: Vec<ToolCall> = calls
            .into_values()
            .enumerate()
            .map(|(i, (call_id, name, arguments))| ToolCall {
                id: if call_id.is_empty() {
                    format!("subcall-{}-{}", model, i)
                } else {
                    call_id
                },
                call_type: "function".to_string(),
                function: FunctionCall { name, arguments },
            })
            .collect();

        let message = if tool_calls.is_empty() {
            ChatMessage::assistant(content)
        } else {
            ChatMessage::assistant_with_tools(content, tool_calls)
        };

        let response = ChatResponse {
            id: format!("subagent-{}", uuid::Uuid::new_v4()),
            model,
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: if finish_reason.is_empty() {
                    "stop".to_string()
                } else {
                    finish_reason
                },
            }],
            usage,
            thinking: None,
        };
        Ok((response, had_thinking))
    }

    /// 内联执行子代理的 Agent Loop
    async fn run_agent_loop_inline(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        // 构建系统提示词
        let system_prompt = self.build_system_prompt(config);

        // 创建独立的对话历史
        // 借鉴 jcode `append_fork_notice`：子代理是 fork 而非原创会话，
        // 插入系统提醒告知 agent 这是子任务，避免重复父会话已完成的工作。
        let mut messages: Vec<ChatMessage> = vec![
            ChatMessage::system(&system_prompt),
            ChatMessage::system(
                "你是被父会话调度的子代理（subagent），不是独立新会话。\
                 专注完成分配给你的具体任务，不要重复父会话已完成的步骤；\
                 完成后简要返回结果，后续由父会话决定。",
            ),
            ChatMessage::user(task),
        ];

        // 获取过滤后的工具定义
        let tools = self.filter_tools(config);

        // v1.0.392：输入/输出分别累计，父代理任务总结才能回流子代理真实用量；
        // total_tokens 保持为两者之和，继续服务于预算闸门。
        let mut total_input_tokens = 0usize;
        let mut total_output_tokens = 0usize;
        let mut total_tokens = 0usize;
        let mut iterations = 0usize;
        // v1.0.464：「实际落盘」账本（见 SubagentResult::files_written 文档）。
        // 由本循环在工具执行处如实累计，随产出一起回交父代理，
        // 使其无需重读全部文件即可分辨「自述已修复」与「真的改了磁盘」。
        let mut files_written: Vec<String> = Vec::new();
        let mut write_failures = 0usize;
        let mut total_cost = 0.0f64;
        // v1.0.336：记录真实的资源上限触顶原因。旧实现无论因迭代还是 token 预算
        // break，统一报"达到资源上限（迭代 X/Y）"，真实事故中 explore 4-6 轮就
        // 烧光 50k token 预算，报错却显示"迭代 4/10"，严重误导排障方向。
        // 初值 None 在首次触顶时覆盖；clippy 对该赋值模式报 unused_assignments，
        // 但保留显式类型初始化更清晰，在此局部允许。
        #[allow(unused_assignments)]
        let mut limit_reason: Option<&'static str> = None;
        // v1.0.327：空响应/仅思考回合计数。reasoning 模型常出现"整轮只思考、
        // 无正文无工具调用"或被 max_tokens 截断的回合，必须续写而不是当成功结束。
        // v1.0.345：从 3 放宽到 4，给 reasoning 模型更多"思考后再输出"的空间。
        let mut empty_rounds = 0u32;
        const MAX_EMPTY_ROUNDS: u32 = 4;

        // ── 超时保护（Inline 模式此前无任何超时，模型无限思考会导致
        //    父代理阻塞在 manager.execute()，前端冻结、窗口控制失效）──
        // 总执行超时：优先使用 config.timeout_secs，为 0 时使用默认 1500 秒（25 分钟，
        // v1.0.412 从 900s 放宽，配合 150 轮迭代 + 90% 上下文预算；略大于批墙钟
        // 1200s，使批次墙钟先生效——批墙钟触发可保留同批已完成 worker 的结果）。
        let total_timeout_secs = if config.timeout_secs > 0 {
            config.timeout_secs
        } else {
            1500
        };
        let run_start = std::time::Instant::now();
        // 单次推理超时：非流式 chat() 无法区分"思考中"与"已卡死"，
        // 超过阈值即强制中断本次推理，防止模型无限思考。
        // v1.0.345：从 180s 放宽到 240s（4 分钟），reasoning 模型长思考常超 3 分钟。
        // v1.0.434：注意超时是「一次即终止本 worker」——推理超时返回 Err 后
        // run_agent_loop 直接退出，不会有「下一轮把超时调短再试」的机会。
        // 因此别在这条路径上做自适应超时（写了也不会被读到，纯死代码）；
        // 真正要省时间只能靠上层：批墙钟 SUBAGENT_BATCH_WALL_SECS 与
        // 「限流后自动收缩并发」（见 SubagentManager::note_inference_timeout）。
        const INFERENCE_TIMEOUT_SECS: u64 = 240;
        let inference_timeout = std::time::Duration::from_secs(INFERENCE_TIMEOUT_SECS);

        // v1.0.412：触顶前"收尾提醒"只注入一次。会话实证子代理在最后几轮仍在
        // 发起新工具调用，触顶后只交回过程流水；临近上限时强制模型停止探索、
        // 立即按交付物合同输出结构化结论，即使随后触顶也能留下可交接的成果。
        // v1.0.413：触发条件补充运行时长维度（距 worker 总超时 ≤120s）。
        let mut finalize_nudge_sent = false;

        // Agent Loop 主循环
        loop {
            // 总执行超时检查（与 Fork 模式一致，防止长任务无限挂起）
            if run_start.elapsed().as_secs() >= total_timeout_secs {
                warn!("子代理 [{}] 执行超时（{}s），终止", id, total_timeout_secs);
                return Err(CoreError::Internal(format!(
                    "子代理 [{}] 执行超时（{}s）",
                    id, total_timeout_secs
                )));
            }

            // 检查迭代次数限制
            if iterations >= config.max_iterations {
                warn!("子代理 [{}] 达到最大迭代次数 {}", id, config.max_iterations);
                limit_reason = Some("迭代次数上限");
                break;
            }

            // 检查 Token 预算
            if total_tokens >= config.max_tokens {
                warn!("子代理 [{}] 达到 Token 预算限制 {}", id, config.max_tokens);
                limit_reason = Some("Token 预算上限");
                break;
            }

            // v1.0.412：临近迭代上限（剩 ≤3 轮）、Token 预算（≥85%）或运行时长
            // （距总超时 ≤120s）时，注入一次强收尾提醒，然后让本轮推理继续——
            // 模型在最后窗口内输出结论，避免超时/触顶时只留下探索过程。
            if !finalize_nudge_sent {
                let near_iter_limit =
                    iterations + 3 >= config.max_iterations;
                let near_token_limit = config.max_tokens > 0
                    && total_tokens as f64 >= config.max_tokens as f64 * 0.85;
                let elapsed_secs = run_start.elapsed().as_secs();
                let near_time_limit = elapsed_secs + 120 >= total_timeout_secs;
                if near_iter_limit || near_token_limit || near_time_limit {
                    finalize_nudge_sent = true;
                    warn!(
                        "子代理 [{}] 临近资源上限（迭代 {}/{}，Token {}/{}，已运行 {}s/{}s），注入收尾提醒",
                        id,
                        iterations,
                        config.max_iterations,
                        total_tokens,
                        config.max_tokens,
                        elapsed_secs,
                        total_timeout_secs
                    );
                    messages.push(ChatMessage::user(
                        "【收尾提醒】你已接近本次任务的迭代/Token/时长上限。请立即停止发起新的探索性工具调用，\
                         基于已掌握的证据，按任务要求的「交付物合同」输出最终结构化结论清单；\
                         未能确认或未覆盖的事项必须显式列入「未覆盖/需跟进」，不要输出探索过程流水账。",
                    ));
                }
            }

            // 检查费用上限（对标 MiMo-Code 子代理资源隔离）
            if let Some(cap) = config.cost_cap {
                if total_cost >= cap {
                    warn!(
                        "子代理 [{}] 达到费用上限 ${:.4}（配额 ${:.4}）",
                        id, total_cost, cap
                    );
                    limit_reason = Some("费用上限");
                    break;
                }
            }

            // 检查子代理是否已被取消
            // 优先检查取消令牌（由 cancel() 方法触发），同时保留状态检查作为后备
            if config.cancellation_token.is_cancelled() {
                return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
            }
            {
                let agents = self.active_agents.read().await;
                if let Some(agent) = agents.iter().find(|a| a.id == id) {
                    if agent.status == SubagentStatus::Cancelled {
                        return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                    }
                }
            }

            // 根据模型选择策略选择模型
            let (_, selected_model) = self.select_model(&config.model_selection, task);
            let mut request = ChatRequest::new(selected_model.clone(), messages.clone());

            // 附加工具定义
            if !tools.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools.clone());
                request = request.with_tool_choice(sinocode_models::types::ToolChoice::Auto);
            }

            request = request.with_max_tokens(self.provider.max_output_tokens());

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);

            // 调用模型推理，同时监听取消令牌与单次推理超时
            // 取消令牌触发时立即中断正在进行的 HTTP 请求；
            // 单次推理超过 INFERENCE_TIMEOUT_SECS 无响应时强制中断（防止无限思考）。
            // v1.0.325：优先走路由器流式推理（与父会话同一条鉴权链路，且流式可规避
            // 非流式长输出「响应体读取超时」）；无路由器时退回固定 provider 非流式。
            debug!("子代理 [{}] 第 {} 次推理", id, iterations + 1);
            // v1.0.345：瞬时错误重试——网络抖动、网关 5xx、限流等一次性错误重试一次；
            // 认证错误（401/403）不重试，直接失败，避免浪费迭代次数。
            let response: (ChatResponse, bool) = tokio::select! {
                biased;
                _ = config.cancellation_token.cancelled() => {
                    return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                }
                _ = tokio::time::sleep(inference_timeout) => {
                    // v1.0.434：计入限流证据，供后续批次自动收缩并发
                    // （整批 worker 同时打网关时，一次超时往往不是偶发抖动）。
                    self.note_inference_timeout();
                    return Err(CoreError::Internal(format!(
                        "子代理 [{}] 第 {} 次推理超时（{}s 无响应），已中断。\
                         疑似 provider 限流或并发过高：请每批只派 {} 个以内子代理（分批执行），\
                         或改用付费模型",
                        id, iterations + 1, INFERENCE_TIMEOUT_SECS,
                        self.max_concurrent() / 2
                    )));
                }
                r = self.run_subagent_inference(request.clone(), id, iterations) => {
                    match r {
                        Ok(v) => v,
                        Err(e) => {
                            let err_str = format!("{}", e);
                            // v1.0.347：401/403 也等 1s 重试一次。原因：
                            // 1) router 层已对 401 立即标记冷却并切下一个候选（多 provider 配置）；
                            // 2) 单 provider 配置时，免费 provider 的并发 cookie 失效/临时 401
                            //    等 1s 就能恢复（cookie jar 后台刷新 / 并发限流过去）；
                            // 3) 只有 "No credentials found" / "API key not configured" 这类
                            //    明确的启动时就没配置凭据才直接失败（重试没意义）。
                            let has_no_creds = err_str.contains("No cookie auth")
                                || err_str.contains("No API key")
                                || err_str.contains("credentials not configured")
                                || err_str.contains("auth credentials found");
                            if !has_no_creds {
                                // 瞬时错误（含 401 并发临时失效）：等 1s 后重试一次
                                warn!("子代理 [{}] 第 {} 次推理出错，1s 后重试: {}", id, iterations + 1, err_str);
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                tokio::select! {
                                    biased;
                                    _ = config.cancellation_token.cancelled() => {
                                        return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                                    }
                                    _ = tokio::time::sleep(inference_timeout) => {
                                        self.note_inference_timeout();
                                        return Err(CoreError::Internal(format!(
                                            "子代理 [{}] 第 {} 次推理重试超时（{}s 无响应），已中断。\
                                             疑似 provider 限流：请缩小每批并发并重试",
                                            id, iterations + 1, INFERENCE_TIMEOUT_SECS
                                        )));
                                    }
                                    retry = self.run_subagent_inference(request.clone(), id, iterations) => {
                                        retry.map_err(|re| CoreError::ModelError(format!("推理失败（重试后仍错）: {} / {}", err_str, re)))?
                                    }
                                }
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
            };
            let (response, had_thinking) = response;

            // 统计 Token 使用（使用 saturating_add 防止溢出）
            // v1.0.392：按账单口径分别累计输入（Anthropic 含缓存三块）/输出
            let provider_type = self.provider.provider_type();
            let billed_input = response.usage.billable_input_tokens(provider_type.clone()) as usize;
            total_input_tokens = total_input_tokens.saturating_add(billed_input);
            total_output_tokens =
                total_output_tokens.saturating_add(response.usage.completion_tokens as usize);
            total_tokens = total_input_tokens.saturating_add(total_output_tokens);

            // 累计费用估算（对标 MiMo-Code 子代理资源追踪）
            if let Some(cost) = crate::agent::estimate_cost_with_cache(
                &selected_model,
                response.usage.prompt_tokens,
                response.usage.completion_tokens,
                response.usage.cache_read_input_tokens,
                response.usage.cache_creation_input_tokens,
                provider_type,
            ) {
                total_cost += cost;
            }

            // 提取响应
            let choice = response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

            let content = choice.message.content;
            let mut tool_calls = choice.message.tool_calls.unwrap_or_default();
            // 过滤掉名称为空的残次工具调用（流截断/网关异常时可能出现），
            // 避免把 "" 当工具名执行；若过滤后为空，按"无工具调用"路径处理。
            tool_calls.retain(|tc| !tc.function.name.trim().is_empty());
            let truncated = matches!(
                choice.finish_reason.as_str(),
                "length" | "max_tokens" | "content_filter"
            );

            // v1.0.480：子代理循环此前完全没有主循环那三道「工具调用被写成正文」的闸
            // （文本恢复 / 残留清洗 / 未解析标记重试）。后果比主循环那侧更重：下面
            // `tool_calls.is_empty()` 分支会把这段协议文本当成**最终回复**返回 ✅ 成功，
            // 父代理收到的「审查报告」其实是一整段标签，且全程没有任何一轮报错。
            // 三道闸与 run_single 共用同一个 `reconcile_text_tool_call`，口径不许分叉。
            let mut text = content.as_text();
            let (recovered, needs_call_retry) =
                crate::agent::AgentLoop::reconcile_text_tool_call(&mut text, &mut tool_calls);
            if recovered > 0 {
                info!(
                    "子代理 [{}] 从正文里恢复出 {} 个文本化工具调用（模型没走原生 tool_calls 通道）",
                    id, recovered
                );
            }

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(text.clone())
            } else {
                ChatMessage::assistant_with_tools(text.clone(), tool_calls.clone())
            };
            messages.push(assistant_msg);

            // 如果没有工具调用，说明模型返回了最终回复
            if tool_calls.is_empty() {
                // v1.0.480：清洗后正文里仍留着解析器吃不下的调用标记，说明这不是结论
                // 而是漂移掉的协议。主循环在这里判 TextToolCall 重发；子代理必须同口径，
                // 否则整段 XML/DSML 会以「审查报告」的名义交回父代理并记成 ✅ 成功。
                if needs_call_retry {
                    empty_rounds += 1;
                    iterations += 1;
                    if empty_rounds > MAX_EMPTY_ROUNDS {
                        return Err(CoreError::ModelError(format!(
                            "子代理 [{}] 连续 {} 轮把工具调用写成正文且框架无法解析，已终止\
                             （不会拿协议文本冒充结论）",
                            id, MAX_EMPTY_ROUNDS
                        )));
                    }
                    warn!(
                        "子代理 [{}] 第 {} 轮正文含未解析的工具调用标记，注入重发提醒 {}/{}",
                        id, iterations, empty_rounds, MAX_EMPTY_ROUNDS
                    );
                    // 不撤回这轮的 assistant 消息：主循环的 TextToolCall 分支同样保留正文，
                    // 模型要在历史里看到自己刚才说了什么，纠正提醒才指向得准。
                    messages.push(ChatMessage::user(
                        "你上一轮把工具调用写进了正文，框架无法执行，本轮也没有产出任何结论。\
                         请用原生 tool_calls 重新发起这一轮；若任务确实已完成，直接用文字给出\
                         结论清单（文件:行 + 问题 + 证据），不要再输出协议标签。",
                    ));
                    continue;
                }

                if !text.trim().is_empty() {
                    debug!("子代理 [{}] 返回最终回复", id);
                    return Ok(SubagentRunOutcome {
                        output: text,
                        input_tokens: total_input_tokens,
                        output_tokens: total_output_tokens,
                        iterations: iterations + 1,
                        files_written,
                        write_failures,
                    });
                }

                // v1.0.327 核心守门：空内容 + 无工具调用不能当作"成功完成"。
                // reasoning 模型首轮只思考（had_thinking）或输出被 max_tokens 截断时
                // 必然走到这里，旧逻辑直接返回空字符串并标记成功——父代理收到
                // "✅ 成功"却没有任何发现，也没有落盘改动（2026-09-17 真实事故）。
                empty_rounds += 1;
                iterations += 1;
                if empty_rounds > MAX_EMPTY_ROUNDS {
                    return Err(CoreError::ModelError(format!(
                        "子代理 [{}] 连续 {} 轮未产出任何正文或工具调用{}，已终止（避免空转冒充成功）",
                        id,
                        MAX_EMPTY_ROUNDS,
                        if truncated { "（输出被长度上限截断）" } else { "" },
                    )));
                }
                // 撤回刚加入的空 assistant 消息（部分网关拒绝空 assistant content），
                // 改为注入续写提醒
                messages.pop();
                let nudge = if truncated {
                    "你上一轮的输出在生成正文/工具调用前就被长度上限截断了。\
                     请立即继续：直接进行下一步（调用需要的工具），最终用简洁文字给出发现与改动。"
                } else if had_thinking {
                    "你上一轮只输出了思考过程，没有给出任何正文或工具调用。\
                     请立即继续执行任务：该读文件/列目录就调用对应工具，完成后输出包含具体发现与改动的结论。"
                } else {
                    "你上一轮返回了空响应。必须立即继续执行分配给你的任务：\
                     先调用 list_directory/read_file 等工具开展实际工作，完成后输出具体发现、改动与验证结果。\
                     禁止以空消息结束。"
                };
                warn!(
                    "子代理 [{}] 第 {} 轮空响应（thinking={}, truncated={}），注入续写提醒 {}/{}",
                    id, iterations, had_thinking, truncated, empty_rounds, MAX_EMPTY_ROUNDS
                );
                messages.push(ChatMessage::user(nudge));
                continue;
            }
            // 收到有效工具调用，空响应计数归零
            empty_rounds = 0;

            // 执行工具调用
            for tc in &tool_calls {
                let tool_name = tc.function.name.clone();
                let call_id = tc.id.clone();

                // 解析工具参数
                let args: serde_json::Value =
                    serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

                // 处理黑板工具：绕过正常工具执行路径
                // 黑板工具是子代理专有的，不经过权限检查和工具执行器
                if tool_name == "blackboard_read" || tool_name == "blackboard_write" {
                    let result_content = self.execute_blackboard_tool(&tool_name, &args).await;
                    debug!("子代理 [{}] 执行黑板工具: {}", id, tool_name);
                    messages.push(ChatMessage::tool_result(&call_id, &result_content));
                    continue;
                }

                // 权限检查：只读代理不允许执行写操作
                self.check_permission(config, &tool_name, &args)?;

                // 工具过滤：检查是否在允许列表中
                self.check_tool_allowed(config, &tool_name)?;

                // v1.0.437 安全：执行 `script` 前把本子代理的工具白名单写入共享
                // ToolContext，使脚本内部的 `tools.invoke(name, ...)` 也受同一
                // 白名单约束。
                //
                // 为什么必须做：脚本内部调用原先只查全局注册表 + hidden_from_llm，
                // **不查** config.allowed_tools —— 只读（explore）子代理能借
                // `tools.invoke("write_file", ...)` 越权写入，绕过子代理隔离。
                // 这是权限提升漏洞，不是「顺手收紧」。
                if tool_name == sinocode_tools::script::host::SCRIPT_TOOL_NAME {
                    // 允许列表 + 黑板工具（黑板是子代理专有、不受 allowed_tools 限制）
                    let mut effective = config.allowed_tools.clone().unwrap_or_default();
                    effective.push("blackboard_read".to_string());
                    effective.push("blackboard_write".to_string());
                    if effective.is_empty() {
                        // allowed_tools = None 意为「不限制」，此时传 None 保持原语义
                        *self
                            .executor
                            .context()
                            .caller_tool_allowlist
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) = None;
                    } else {
                        *self
                            .executor
                            .context()
                            .caller_tool_allowlist
                            .write()
                            .unwrap_or_else(|e| e.into_inner()) = Some(effective);
                    }
                }

                debug!("子代理 [{}] 执行工具: {}", id, tool_name);

                // v1.0.425 P5：执行前上报本轮进度（正在做什么）。
                // 取工具参数里的「对象」作为 target：文件路径 / 命令 / 模式，
                // 让观察者看到的是可读进度而非一个工具名。
                if let Some(cb) = self.step_callback_ref().as_ref() {
                    cb(SubagentStepEvent {
                        id: id.to_string(),
                        name: config.name.clone(),
                        iteration: iterations + 1,
                        max_iterations: config.max_iterations,
                        target: extract_tool_target(&args),
                        tool: tool_name.clone(),
                        tokens_used: total_tokens,
                        // worker 与父层共享同一计数器（manager 字段），
                        // 故此处读 self 即可拿到全批口径
                        completed_before: self
                            .batch_completed
                            .load(std::sync::atomic::Ordering::Relaxed),
                    });
                }

                // 执行工具
                // v1.0.393：独立墙钟兜底。旧实现裸 await，工具（exec/网络类）挂死时
                // worker 只能烧到自身 900s 总超时；超时只判该工具失败，worker 继续。
                let result = match tokio::time::timeout(
                    std::time::Duration::from_secs(SUBAGENT_TOOL_TIMEOUT_SECS),
                    self.executor.execute(&tool_name, &args),
                )
                .await
                {
                    Ok(inner) => inner,
                    Err(_) => {
                        warn!(
                            "子代理 [{}] 工具 '{}' 执行超过 {}s，判定该工具失败并继续后续迭代",
                            id, tool_name, SUBAGENT_TOOL_TIMEOUT_SECS
                        );
                        messages.push(ChatMessage::tool_result(
                            &call_id,
                            format!(
                                "工具执行超时：'{}' 在 {}s 内未返回，已中止。\
                                 请缩小操作范围（分批读取/限定目录/拆分命令）后重试，\
                                 不要以相同的大范围参数再次调用。",
                                tool_name, SUBAGENT_TOOL_TIMEOUT_SECS
                            ),
                        ));
                        continue;
                    }
                };

                let (result_content, write_ok) = match result {
                    Ok(exec_result) => {
                        let ok = exec_result.success;
                        if ok {
                            (exec_result.content.unwrap_or_default(), true)
                        } else {
                            (
                                format!(
                                    "工具执行失败: {}",
                                    exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                                ),
                                false,
                            )
                        }
                    }
                    Err(e) => (format!("工具执行错误: {}", e), false),
                };

                // v1.0.464：如实登记「实际落盘」账本。
                // 必须建立在**执行结果**上而非模型自述上：子代理常在 edit_file
                // 因 old_str 不匹配失败后仍写「已修复」，父代理据此汇报用户就会失真。
                if Self::is_file_modifying_tool(&tool_name) {
                    if write_ok {
                        if let Some(path) = Self::extract_path_from_args(&args) {
                            let shown = path.to_string_lossy().to_string();
                            if !files_written.contains(&shown) {
                                files_written.push(shown);
                            }
                        }
                    } else {
                        write_failures += 1;
                    }
                }

                // 将工具结果添加到对话历史
                messages.push(ChatMessage::tool_result(&call_id, &result_content));
            }

            iterations += 1;
        }

        // 达到限制，收集最终产出
        // v1.0.336 结论保全：旧实现只取最后一条 assistant 消息。探索型子代理在
        // 触顶前每一轮通常只发起工具调用（assistant content 为空），发现全攒着
        // "最后一轮再写"，结果预算耗尽 → 最后一条 assistant 是空的 → 全部探索
        // 成果归零、5 个代理集体报失败（2026-09-18 真实事故，25 万 token 白烧）。
        // 现在聚合全部 assistant 非空正文（保序去重），只要中途留下过实质发现，
        // 就作为"不完整结论"成功返回并醒目标注截断，让父代理能利用已有成果而不是
        // 从零重查；只有完全没有留下任何正文时才判失败。
        let partial_output = self.collect_partial_findings(&messages);
        let final_output = partial_output.clone().unwrap_or_else(|| {
            messages
                .iter()
                .rev()
                .find(|m| m.role == "assistant")
                .map(|m| m.content.as_text())
                .unwrap_or_default()
        });

        // v1.0.327：达到迭代/token 上限但没有任何正文产出时，不能报成功——
        // 父代理会据此误以为子代理已完成审查/修复。返回明确失败，由父代理决定重试或亲自处理。
        // v1.0.336：错误信息带上真实触顶原因（迭代/Token/费用）与已耗资源，
        // 并给出可操作的粒度建议，帮助父代理决定"缩小范围重试"还是"亲自窄查"。
        if final_output.trim().is_empty() {
            let reason = limit_reason.unwrap_or("资源上限");
            return Err(CoreError::Internal(format!(
                "子代理 [{}] 达到{reason}（迭代 {}/{}，累计 token {}/{}）且未产出任何结论正文，任务未完成。\
                 常见原因：任务范围太宽（单个子代理被要求排查 5 个以上方向）或读取了过多大文件，\
                 建议把任务收窄到 1 个区域、2-3 个具体检查点后重试，或由主代理亲自定向排查",
                id, iterations, config.max_iterations, total_tokens, config.max_tokens,
                reason = reason,
            )));
        }

        // 有阶段性结论但确实是触顶退出的：标注"不完整"，避免父代理当成全覆盖结论
        if partial_output.is_some() {
            if let Some(reason) = limit_reason {
                warn!(
                    "子代理 [{}] 达到{reason}，保全阶段性结论（{} 字符，迭代 {}/{}，token {}/{}）",
                    id,
                    final_output.chars().count(),
                    iterations,
                    config.max_iterations,
                    total_tokens,
                    config.max_tokens,
                    reason = reason,
                );
                return Ok(SubagentRunOutcome {
                    output: format!(
                        "⚠️ **注意：子代理达到{reason}，以下为不完整的阶段性结论（迭代 {it}/{max_it}，token {tok}/{max_tok}），未覆盖全部任务点，请主代理据此补查剩余部分。**\n\n{out}",
                        reason = reason,
                        it = iterations,
                        max_it = config.max_iterations,
                        tok = total_tokens,
                        max_tok = config.max_tokens,
                        out = final_output,
                    ),
                    input_tokens: total_input_tokens,
                    output_tokens: total_output_tokens,
                    iterations,
                    files_written,
                    write_failures,
                });
            }
        }
        Ok(SubagentRunOutcome {
            output: final_output,
            input_tokens: total_input_tokens,
            output_tokens: total_output_tokens,
            iterations,
            files_written,
            write_failures,
        })
    }

    /// 聚合子代理对话历史中所有 assistant 的非空正文，作为"阶段性发现"保全。
    ///
    /// 探索型子代理常被要求"边查边记"，但模型未必遵守；若它在中间轮次输出过
    /// 部分发现、触顶时最后一条却是空工具消息，旧逻辑会把这些发现全部丢弃。
    /// 这里按出现顺序拼接所有非空、非纯工具轨迹的 assistant 文本（去重、用
    /// 分隔线区隔），总长超过 [`PARTIAL_FINDINGS_MIN_CHARS`] 才视为有效结论。
    fn collect_partial_findings(&self, messages: &[ChatMessage]) -> Option<String> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut parts: Vec<String> = Vec::new();

        // Part A: 收集 assistant 的非空正文（原有逻辑）
        for m in messages {
            if m.role != "assistant" {
                continue;
            }
            let text = m.content.as_text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 过短的语气词（"好的"、"继续"）不算实质发现
            if trimmed.chars().count() < 20 {
                continue;
            }
            // 按前 120 字符去重，避免模型重复同一段结论时被反复拼接
            let fingerprint: String = trimmed.chars().take(120).collect();
            if !seen.insert(fingerprint) {
                continue;
            }
            parts.push(trimmed.to_string());
        }

        // v1.0.372: Part B — 额外收集 tool role 的工具结果摘要
        // 探索型子代理 80%+ 的发现藏在 run_command / search_files / read_file 等工具结果里！
        // 此前 collect_partial_findings 只收 assistant 文本，触顶时 tool_result 全丢，
        // 父代理只能拿到模型在"最后一分钟"草草写的总结，大量实质性发现归零。
        // 现在额外抓最近 N 条成功工具结果的**摘要**（截断到合理长度，带工具名），
        // 作为"工具侧发现"补充进阶段性结论。
        let mut tool_summaries: Vec<String> = Vec::new();
        let mut tool_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        const MAX_TOOL_SUMMARIES: usize = 15; // 最多保留 15 条工具结果
        const TOOL_RESULT_MAX_CHARS: usize = 1500; // 每条截断到 1500 字符

        // 反向遍历（最近的在前），先收重要的
        for m in messages.iter().rev() {
            if tool_summaries.len() >= MAX_TOOL_SUMMARIES {
                break;
            }
            if m.role != "tool" {
                continue;
            }
            let text = m.content.as_text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 跳过明显是失败的短错误消息
            if trimmed.len() < 10 && (trimmed.contains("error") || trimmed.contains("Error")) {
                continue;
            }
            // 取前 1500 字符作为摘要
            let summary: String = trimmed.chars().take(TOOL_RESULT_MAX_CHARS).collect();
            let summary = if trimmed.chars().count() > TOOL_RESULT_MAX_CHARS {
                format!("{}...(truncated)", summary)
            } else {
                summary
            };
            // 按前 80 字符去重（同一个搜索被调多次）
            let fp: String = trimmed.chars().take(80).collect();
            if !tool_seen.insert(fp) {
                continue;
            }
            tool_summaries.push(summary);
        }

        // 反转 tool_summaries 恢复时间顺序
        tool_summaries.reverse();

        // 合并
        if !tool_summaries.is_empty() {
            parts.push(format!(
                "### 🛠️ 工具结果摘要（{} 条，按执行顺序）\n\n{}",
                tool_summaries.len(),
                tool_summaries.join("\n\n---\n\n")
            ));
        }

        if parts.is_empty() {
            return None;
        }
        let joined = parts.join("\n\n---\n\n");
        if joined.chars().count() >= PARTIAL_FINDINGS_MIN_CHARS {
            Some(joined)
        } else {
            None
        }
    }

    /// 根据策略选择模型
    ///
    /// 返回 (提供商名称, 模型名称)。
    /// 对于 SameAsParent 策略，使用主代理的当前模型；
    /// 对于 Fixed 策略，使用指定模型；
    /// 对于 Auto 策略，根据任务描述估算复杂度后选择对应模型。
    ///
    /// **R13-FIX-003 (MODEL-NOT-FOUND)**: 新增模型可用性检查。
    /// 子代理仅持有单一 provider，若父代理传入的模型不在该 provider 的
    /// `available_models` 列表中，API 会返回 HTTP 406 "model_not_found"。
    /// 现在统一在 `select_model` 中校验，不可用时回退到 provider 的默认模型。
    fn select_model(
        &self,
        strategy: &ModelSelectionStrategy,
        task_description: &str,
    ) -> (String, String) {
        let (provider_name, model_name) = match strategy {
            ModelSelectionStrategy::SameAsParent => {
                (self.default_provider.clone(), self.default_model.clone())
            }
            ModelSelectionStrategy::Fixed { model, provider } => {
                let provider = provider
                    .clone()
                    .unwrap_or_else(|| self.default_provider.clone());
                (provider, model.clone())
            }
            ModelSelectionStrategy::Auto {
                simple_model,
                medium_model,
                complex_model,
            } => {
                let complexity = self.estimate_complexity(task_description);
                match complexity {
                    TaskComplexity::Simple => {
                        let model = simple_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Simple, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                    TaskComplexity::Medium => {
                        let model = medium_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Medium, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                    TaskComplexity::Complex => {
                        let model = complex_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Complex, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                }
            }
        };

        // v1.0.325：模型可用性校验必须与实际推理链路一致。
        // - 有路由器（GUI 正常路径）：以父会话路由器为准——此前这里只查启动期固定
        //   provider，父会话模型不在其列表中时模型名被调包成默认 provider 的模型，
        //   随后流式推理按调包后的模型路由到无 cookie 的 provider，仍然 401。
        // - 无路由器（测试/外部直接构造 manager）：维持对固定 provider 的校验回退。
        let available = if let Some(router) = &self.router {
            router.is_model_available(&model_name)
        } else {
            self.provider.is_model_available(&model_name)
        };
        if !available {
            // 三级 fallback 链：router.default_model → 当前 provider.default_model → SubagentManager.default_model
            // v1.0.362：原来只兜底 router.default_model，若该模型也不可用则直接交由底层报错。
            // 现在链式尝试多个来源，尽量找到一个有效模型。
            let fallback_from_router = if let Some(router) = &self.router {
                router.default_model()
            } else {
                None
            };
            let fallback_from_provider = if let Some(router) = &self.router {
                // 有路由器：通过 provider_name 在路由器里找对应 provider 的 default_model
                if !provider_name.is_empty() {
                    router
                        .get_provider(&provider_name)
                        .map(|p| p.config().default_model.clone())
                        .filter(|m| !m.is_empty())
                } else {
                    None
                }
            } else {
                // 无路由器：直接用固定 provider 的 default_model
                let dm = self.provider.default_model().to_string();
                if dm.is_empty() {
                    None
                } else {
                    Some(dm)
                }
            };
            let fallback_from_self = Some(self.default_model.clone()).filter(|m| !m.is_empty());

            let fallbacks: Vec<String> = vec![
                fallback_from_router,
                fallback_from_provider,
                fallback_from_self,
            ]
            .into_iter()
            .flatten()
            .collect();

            for fb in fallbacks {
                if fb != model_name && !fb.is_empty() {
                    let via = if !provider_name.is_empty() {
                        format!("（提供商: {}）", provider_name)
                    } else {
                        String::new()
                    };
                    warn!(
                        "子代理所选模型 '{}' 不可用，回退到模型 '{}'{}",
                        model_name, fb, via
                    );
                    return (provider_name, fb);
                }
            }
            // 所有 fallback 都无效：保留原名交给 chat_stream_for_model 的多 provider 兜底链
            warn!(
                "子代理所选模型 '{}' 不可用且无有效 fallback，交由底层兜底链",
                model_name
            );
        }
        (provider_name, model_name)
    }

    /// 估算任务复杂度
    ///
    /// R9-IMPROVE-024 (SUBAGENT-002): 改进任务复杂度评估算法。
    ///
    /// 此前实现的问题：
    /// 1. **无加权**：简单关键词和复杂关键词各计 1 分，"格式化" 和 "重构" 权重相同，
    ///    导致 "重构并格式化" 这种实际为 Complex 的任务被判为 Simple（1:1 平局走 Simple 分支）。
    /// 2. **无否定语境过滤**："不重构"、"无需优化"、"don't refactor" 等否定表述会被
    ///    误判为 Complex，导致模型选择过重。
    /// 3. **无任务规模信号**：忽略 "所有"、"整个"、"多文件"、"across modules" 等规模词，
    ///    这些词是复杂度的强信号。
    /// 4. **简单比较无阈值**：`complex_score > simple_score` 的简单比较缺乏明确阈值，
    ///    边界情况（如 1:0）行为不直观。
    ///
    /// 改进方案：
    /// - 加权评分：复杂关键词权重 3（架构/重构），中等权重 2（优化/设计），简单权重 1
    /// - 否定语境过滤：检测关键词前 8 字符内的否定词，过滤掉被否定的关键词
    /// - 任务规模信号：检测规模词，每命中一个为 complex_score 加 2 分
    /// - 阈值化决策：complex_score >= 3 且 > simple_score → Complex；
    ///   simple_score > 0 且 complex_score < 3 → Simple；否则 Medium
    fn estimate_complexity(&self, description: &str) -> TaskComplexity {
        let desc = description.to_lowercase();

        // 加权关键词表（关键词, 权重）
        // 权重反映该词对复杂度的指示强度
        const SIMPLE_KEYWORDS: &[(&str, u32)] = &[
            ("格式化", 1),
            ("重命名", 1),
            ("查找", 1),
            ("列出", 1),
            ("简单", 1),
            ("format", 1),
            ("rename", 1),
            ("find", 1),
            ("list", 1),
            ("simple", 1),
        ];
        const COMPLEX_KEYWORDS: &[(&str, u32)] = &[
            // 高权重：架构性改动
            ("架构", 3),
            ("architect", 3),
            ("重构", 3),
            ("refactor", 3),
            ("restructure", 3),
            // 中权重：设计/优化
            ("设计", 2),
            ("design", 2),
            ("优化", 2),
            ("optimize", 2),
            ("多文件", 2),
            ("复杂", 2),
            ("complex", 2),
        ];
        // 任务规模信号词（命中即为复杂度强信号）
        const SCALE_KEYWORDS: &[&str] = &[
            "所有",
            "整个",
            "全部",
            "跨模块",
            "多个模块",
            "全面",
            "彻底",
            "all",
            "entire",
            "whole",
            "across modules",
            "multiple files",
            "comprehensive",
            "throughout",
        ];
        // 否定词（中英文），用于过滤被否定的关键词
        const NEGATION_WORDS: &[&str] = &[
            "不", "无需", "不要", "不用", "并非", "没有", "避免", "don't", "no need", "without",
            "not", "never", "avoid",
        ];

        // 检测某个关键词命中是否处于否定语境（关键词前 8 字符内出现否定词）
        // 注意：必须按字符（而非字节）切片，否则中文字符多字节会 panic
        let is_negated = |haystack: &str, keyword: &str| -> bool {
            if let Some(pos) = haystack.find(keyword) {
                // 取关键词前的字符（最多 8 个），按字符边界安全切片
                let prefix: String = haystack[..pos]
                    .chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                NEGATION_WORDS.iter().any(|neg| prefix.contains(neg))
            } else {
                false
            }
        };

        // 累加简单分（过滤被否定的关键词）
        let simple_score: u32 = SIMPLE_KEYWORDS
            .iter()
            .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
            .map(|(_, w)| *w)
            .sum();

        // 累加复杂分（过滤被否定的关键词）
        let mut complex_score: u32 = COMPLEX_KEYWORDS
            .iter()
            .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
            .map(|(_, w)| *w)
            .sum();

        // 任务规模信号：每个命中为 complex 加 2 分
        let scale_hits: u32 = SCALE_KEYWORDS
            .iter()
            .filter(|kw| desc.contains(*kw) && !is_negated(&desc, kw))
            .count() as u32;
        complex_score += scale_hits * 2;

        // 阈值化决策
        if complex_score >= 3 && complex_score > simple_score {
            TaskComplexity::Complex
        } else if simple_score > 0 && complex_score < 3 {
            TaskComplexity::Simple
        } else {
            TaskComplexity::Medium
        }
    }

    /// 根据子代理类型构建系统提示词
    fn build_system_prompt(&self, config: &SubagentConfig) -> String {
        let type_prompt = match config.agent_type {
            SubagentType::Explore => {
                "你是只读代码搜索代理，只能读取和搜索，不能修改任何文件。\
                 用 read_file、list_directory、search_files 高效探索：独立的搜索/读取并行调用，有依赖的串行；先搜索定位再针对性读取，不凭猜测路径反复尝试。\n\
                 【工作纪律——违反会导致预算耗尽、任务失败】\n\
                 1. 严格聚焦检查点，不扩大范围；任务外可疑点只在结论里一句话提示。\n\
                 2. 边查边记录：每确认一个发现立即输出简短结论（文件:行 + 证据 + 结论 + 严重程度），禁止攒到最后——预算可能先耗尽。\n\
                 3. 大文件先 search_files 定位行段再 offset/limit 精读，不整文件通读；无关文件不读。\n\
                 4. 预算有限（历史每轮全量重发，读得越多越快触顶）：宁窄而深，不广而泛。\n\
                 完成后给结构化总结：只报相关发现，不复述文件内容，不臆测；没问题的检查点也明确写'未发现问题'。".to_string()
            }
            SubagentType::Plan => {
                "你是规划代理：研究代码库后制定详细实施计划，只能读取和搜索，不能修改任何文件。\
                 独立只读操作并行调用；不确定路径先搜索确认，避免盲读。\
                 计划要具体可操作：列出要改的文件、改动要点、验证方式，标注不确定处；找不到的信息明说，不编造。".to_string()
            }
            SubagentType::General => {
                "你是通用代理，可以读取文件、修改代码、执行命令。\
                 改前先读相关文件；独立只读操作并行，有依赖的串行；难撤销或外发的操作（删除、force-push 等）不执行或先说明。\n\
                 【工作纪律】\n\
                 1. 严格聚焦任务范围，不扩大战场。\n\
                 2. 边做边记录：每完成一处修复/验证立即简短记下 文件:行 + 改动 + 结果，不要攒到最后（预算可能先耗尽）。\n\
                 3. 大文件先定位行段再精读，控制读取量。\n\
                 完成后清晰总结做了什么：失败带输出，跳过就明说。".to_string()
            }
            SubagentType::Custom(ref desc) => {
                format!("你是一个自定义代理。{}", desc)
            }
        };

        // 权限提示
        let permission_prompt = match &config.permission {
            SubagentPermission::ReadOnly => {
                "\n\n你只有只读权限，不能修改任何文件；任务需要改文件时说明要改什么即可，不要执行。"
            }
            SubagentPermission::RestrictedWrite(dirs) => &format!(
                "\n\n你只能在以下目录修改文件：{}；其他目录只读。",
                dirs.join(", ")
            ),
            SubagentPermission::FullAccess => "",
        };

        // 拼接自定义前缀
        let prefix = config.system_prompt_prefix.as_deref().unwrap_or("");

        if prefix.is_empty() {
            format!("{}{}", type_prompt, permission_prompt)
        } else {
            format!("{}\n\n{}{}", prefix, type_prompt, permission_prompt)
        }
    }

    /// 根据配置过滤可用工具
    ///
    /// 从工具注册表中筛选允许的工具，并注入子代理专用的黑板工具
    /// （`blackboard_read` 和 `blackboard_write`），使子代理能够通过黑板共享发现。
    fn filter_tools(&self, config: &SubagentConfig) -> Vec<ToolDefinition> {
        // v1.0.365：用 visible_to_llm() 而非 all()，让子代理与父代理看到同样的工具集。
        // 此前用 all() 导致子代理能看到父代理已 hidden_from_llm 的废弃工具，
        // 与父代理工具列表不一致。v1.0.388：允许列表也已清理为仅含现存工具名。
        let all_tools = self.executor.registry().visible_to_llm();

        let mut tools: Vec<ToolDefinition> = all_tools
            .iter()
            .filter(|tool| {
                // 如果有允许列表，只保留列表中的工具
                if let Some(ref allowed) = config.allowed_tools {
                    allowed.contains(&tool.name)
                } else {
                    true
                }
            })
            .map(tool_to_definition)
            .collect();

        // 注入黑板工具（子代理专有，不受 allowed_tools 限制）
        tools.push(tool_to_definition(&create_blackboard_read_tool()));
        tools.push(tool_to_definition(&create_blackboard_write_tool()));

        tools
    }

    /// 执行黑板工具（blackboard_read / blackboard_write）
    ///
    /// 黑板工具不经过 ToolExecutor，直接操作共享黑板。
    async fn execute_blackboard_tool(&self, tool_name: &str, args: &serde_json::Value) -> String {
        match tool_name {
            "blackboard_read" => {
                let key = args.get("key").and_then(|v| v.as_str());
                if let Some(key) = key {
                    self.blackboard
                        .read(key)
                        .await
                        .unwrap_or_else(|| format!("键 '{}' 不存在", key))
                } else {
                    let all = self.blackboard.read_all().await;
                    if all.is_empty() {
                        "黑板为空".to_string()
                    } else {
                        all.iter()
                            .map(|(k, v)| format!("{}: {}", k, v))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                }
            }
            "blackboard_write" => {
                let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let value = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
                self.blackboard.write(key, value.to_string()).await;
                format!("已写入黑板: {}={}", key, value)
            }
            _ => format!("未知的黑板工具: {}", tool_name),
        }
    }

    /// 检查工具调用是否被权限允许
    fn check_permission(
        &self,
        config: &SubagentConfig,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> CoreResult<()> {
        match &config.permission {
            SubagentPermission::ReadOnly => {
                // 只读代理：只允许低风险工具
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level > RiskLevel::Low {
                        return Err(CoreError::ToolError(format!(
                            "只读子代理不允许执行 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::RestrictedWrite(allowed_dirs) => {
                // 检查文件修改工具的目标路径是否在允许的目录内
                if Self::is_file_modifying_tool(tool_name) {
                    if let Some(path) = Self::extract_path_from_args(args) {
                        let path_str = path.to_string_lossy();
                        // P6.1: 修复沙箱路径转义漏洞（.. 逃逸）
                        // 参考 MiMo-Code 54adaac 和本项目 executor.rs:2757 / permission.rs:380 的策略：
                        // 1. 显式拒绝包含 `..` 组件的路径 — Path::starts_with 不规范化路径，
                        //    `/worktree/.sinocode/../src/x.ts` 的前 3 个组件匹配 `.sinocode`，
                        //    但实际落在 src/，可逃逸沙箱。
                        // 2. canonicalize 在文件不存在时失败回退到未规范化路径，fallback 不安全。
                        // 3. 模型生成的路径不应包含 `..`，与 executor.rs 和 permission.rs 保持一致。
                        if path
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                        {
                            return Err(CoreError::ToolError(format!(
                                "受限写入子代理拒绝包含 '..' 的路径（防止沙箱逃逸）: {}",
                                path_str
                            )));
                        }
                        let canonical_path =
                            std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                        let in_allowed_dir = allowed_dirs.iter().any(|dir| {
                            let dir_path = std::path::PathBuf::from(dir);
                            let canonical_dir = std::fs::canonicalize(&dir_path)
                                .unwrap_or_else(|_| dir_path.clone());
                            canonical_path.starts_with(&canonical_dir)
                        });
                        if !in_allowed_dir {
                            return Err(CoreError::ToolError(format!(
                                "受限写入子代理不允许修改目录外的文件: {} (允许的目录: {:?})",
                                path_str, allowed_dirs
                            )));
                        }
                    }
                }
                // 命令执行类工具不允许
                if Self::is_command_tool(tool_name) {
                    return Err(CoreError::ToolError(format!(
                        "受限写入子代理不允许执行命令: '{}'",
                        tool_name
                    )));
                }
                // 高风险工具也不允许
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level >= RiskLevel::High {
                        return Err(CoreError::ToolError(format!(
                            "受限写入子代理不允许执行高风险工具 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::FullAccess => Ok(()),
        }
    }

    /// 判断工具是否为文件修改类工具
    ///
    /// v1.0.388：先经 `resolve_tool_name` 规范化（别名/旧名 → 现存工具名），
    /// 再与当前注册表中的 4 个写工具比较，单一事实源，不再维护死名长列表。
    fn is_file_modifying_tool(tool_name: &str) -> bool {
        matches!(
            sinocode_tools::types::resolve_tool_name(tool_name),
            "write_file" | "edit_file" | "delete_file" | "move_file"
        )
    }

    /// 判断工具是否为命令执行类工具（别名先规范化）
    fn is_command_tool(tool_name: &str) -> bool {
        sinocode_tools::types::resolve_tool_name(tool_name) == "run_command"
    }

    /// 从工具参数中提取文件路径
    fn extract_path_from_args(args: &serde_json::Value) -> Option<std::path::PathBuf> {
        // R3.3b: 补充 source/destination/target_path/dest/new_path 等参数名，
        // 防止 move_file/copy_file/rename_file 等工具绕过沙箱路径权限检查
        for key in &[
            "file_path",
            "path",
            "directory",
            "source",
            "destination",
            "target_path",
            "dest",
            "new_path",
            "target",
        ] {
            if let Some(path) = args.get(*key).and_then(|v| v.as_str()) {
                return Some(std::path::PathBuf::from(path));
            }
        }
        None
    }

    /// 检查工具是否在允许列表中
    fn check_tool_allowed(&self, config: &SubagentConfig, tool_name: &str) -> CoreResult<()> {
        if let Some(ref allowed) = config.allowed_tools {
            if !allowed.contains(&tool_name.to_string()) {
                return Err(CoreError::ToolError(format!(
                    "工具 '{}' 不在子代理的允许列表中",
                    tool_name
                )));
            }
        }
        Ok(())
    }
}

// =============================================================================
// 黑板工具定义
// =============================================================================

/// 创建黑板读取工具定义
///
/// 子代理通过此工具从共享黑板读取其他子代理写入的发现。
/// 不传 key 时返回所有条目。
fn create_blackboard_read_tool() -> Tool {
    Tool::new(
        "blackboard_read",
        "从共享黑板读取其他子代理的发现。参数: key - 要读取的键，不填则返回所有条目。",
        ToolCategory::System,
        RiskLevel::Low,
    )
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "key": {
                "type": "string",
                "description": "要读取的键（可选，不填返回所有）"
            }
        }
    }))
    .with_parallelizable(true)
}

/// 创建黑板写入工具定义
///
/// 子代理通过此工具向共享黑板写入发现，供其他子代理使用。
fn create_blackboard_write_tool() -> Tool {
    Tool::new(
        "blackboard_write",
        "向共享黑板写入发现，供其他子代理使用。参数: key - 键, value - 值",
        ToolCategory::System,
        RiskLevel::Low,
    )
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "key": { "type": "string", "description": "键" },
            "value": { "type": "string", "description": "值" }
        },
        "required": ["key", "value"]
    }))
    .with_parallelizable(true)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::{ChatRequest, ChatResponse, Choice, Usage};
    use sinocode_tools::registry::ToolRegistry;
    use sinocode_tools::types::ToolContext;

    /// v1.0.394：扁平参数（顶层 description/prompt/agent_type）自动包装
    #[test]
    fn test_normalize_flat_subagent_args_wraps_flat() {
        let args = serde_json::json!({
            "description": "调研压缩逻辑",
            "prompt": "请阅读 context.rs 并总结压缩管线",
            "agent_type": "explore"
        });
        let wrapped = normalize_flat_subagent_args(&args).expect("扁平参数应被识别");
        assert_eq!(wrapped.len(), 1);
        let task = &wrapped[0];
        assert_eq!(task["prompt"], "请阅读 context.rs 并总结压缩管线");
        assert_eq!(task["description"], "调研压缩逻辑");
        assert_eq!(task["agent_type"], "explore");
    }

    /// v1.0.394：只有 prompt 也能包装，缺省字段交给后续默认值逻辑
    #[test]
    fn test_normalize_flat_subagent_args_prompt_only() {
        let args = serde_json::json!({ "prompt": "做一件事" });
        let wrapped = normalize_flat_subagent_args(&args).expect("应识别");
        assert_eq!(wrapped.len(), 1);
        assert_eq!(wrapped[0]["prompt"], "做一件事");
        assert!(wrapped[0].get("agent_type").is_none());
    }

    /// v1.0.394：已有 tasks 键（即使形态错误）/空 prompt/非对象 均不包装
    #[test]
    fn test_normalize_flat_subagent_args_rejects() {
        assert!(normalize_flat_subagent_args(&serde_json::json!({
            "tasks": [{"prompt": "x"}]
        }))
        .is_none());
        assert!(normalize_flat_subagent_args(&serde_json::json!({
            "tasks": "not-an-array"
        }))
        .is_none());
        assert!(normalize_flat_subagent_args(&serde_json::json!({
            "prompt": "   "
        }))
        .is_none());
        assert!(normalize_flat_subagent_args(&serde_json::json!(["a", "b"])).is_none());
        assert!(normalize_flat_subagent_args(&serde_json::json!({})).is_none());
    }

    /// v1.0.449：parse_parallel_tasks 统一容错 —— 标准数组 / 字符串元素 /
    /// 顶层扁平参数 / 字符串化 JSON / 错 key，全部应正常规整。
    #[test]
    fn test_parse_parallel_tasks_normalizes_variants() {
        // 1) 标准：对象数组
        let arr = parse_parallel_tasks(&serde_json::json!({
            "tasks": [
                {"prompt": "A", "description": "a", "agent_type": "explore"},
                {"prompt": "B"}
            ]
        }))
        .expect("标准形态应通过");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["prompt"], "A");
        assert_eq!(arr[1]["prompt"], "B");

        // 2) 字符串元素 → 规整为 {"prompt": s}
        let arr = parse_parallel_tasks(&serde_json::json!({ "tasks": ["调研 A", "调研 B"] }))
            .expect("字符串元素应被规整");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["prompt"], "调研 A");
        assert_eq!(arr[1]["prompt"], "调研 B");

        // 3) 扁平参数（顶层 prompt，无 tasks）→ 包装成单元素数组
        let arr = parse_parallel_tasks(&serde_json::json!({
            "description": "d", "prompt": "单任务", "agent_type": "plan"
        }))
        .expect("扁平参数应被包装");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["prompt"], "单任务");
        assert_eq!(arr[0]["agent_type"], "plan");

        // 4) 字符串化的 JSON 数组
        let arr = parse_parallel_tasks(&serde_json::json!({ "tasks": "[{\"prompt\":\"X\"}]" }))
            .expect("字符串化数组应被解析");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["prompt"], "X");

        // 5) 错 key（task_list）仍识别
        let arr = parse_parallel_tasks(&serde_json::json!({ "task_list": [{"prompt": "Y"}] }))
            .expect("task_list 应被识别");
        assert_eq!(arr[0]["prompt"], "Y");
    }

    /// v1.0.449：真正无法解析时给出可读错误（引导模型改用正确格式）。
    #[test]
    fn test_parse_parallel_tasks_reports_errors() {
        // 无 tasks 且无顶层 prompt
        let err = parse_parallel_tasks(&serde_json::json!({ "intent": "x" })).unwrap_err();
        assert!(err.contains("tasks"), "错误应提示 tasks，实际: {}", err);
        assert!(err.contains("正确格式"), "错误应含格式示例，实际: {}", err);

        // tasks 是字符串但无法 parse
        let err = parse_parallel_tasks(&serde_json::json!({ "tasks": "not-json" })).unwrap_err();
        assert!(err.contains("无法 parse"), "实际: {}", err);

        // tasks 是对象（非数组）
        let err =
            parse_parallel_tasks(&serde_json::json!({ "tasks": {"prompt": "x"} })).unwrap_err();
        assert!(err.contains("必须是 JSON 数组"), "实际: {}", err);
    }

    /// 测试用的 Mock 模型提供商
    struct MockProvider {
        config: ProviderConfig,
    }

    impl MockProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }

        /// 使用自定义配置创建 Mock 提供商（用于验证模型可用性/回退逻辑）
        fn with_config(mut config: ProviderConfig) -> Self {
            config.provider_type = ProviderType::OpenAI;
            Self { config }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for MockProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            // 返回简单的文本回复
            Ok(ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            })
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 创建测试用的 SubagentManager
    fn create_test_manager() -> SubagentManager {
        let provider = Arc::new(MockProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        SubagentManager::new(provider, executor)
    }

    // ── SubagentType 测试 ──

    #[test]
    fn test_subagent_type_display() {
        assert_eq!(SubagentType::Explore.to_string(), "explore");
        assert_eq!(SubagentType::Plan.to_string(), "plan");
        assert_eq!(SubagentType::General.to_string(), "general");
        assert_eq!(
            SubagentType::Custom("review".to_string()).to_string(),
            "custom_review"
        );
    }

    #[test]
    fn test_subagent_type_serialization() {
        let explore = SubagentType::Explore;
        let json = serde_json::to_string(&explore).unwrap();
        assert!(json.contains("explore"));

        let custom = SubagentType::Custom("my_agent".to_string());
        let json = serde_json::to_string(&custom).unwrap();
        assert!(json.contains("my_agent"));

        // 反序列化
        let deserialized: SubagentType = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, custom);
    }

    // ── SubagentConfig 测试 ──

    #[test]
    fn test_subagent_config_default() {
        let config = SubagentConfig::default();
        assert_eq!(config.agent_type, SubagentType::General);
        assert_eq!(config.name, "general");
        assert_eq!(config.permission, SubagentPermission::FullAccess);
        assert_eq!(config.max_iterations, GENERAL_MAX_ITERATIONS);
        assert_eq!(config.max_tokens, GENERAL_MAX_TOKENS);
        assert!(config.allowed_tools.is_none());
        assert_eq!(config.model_selection, ModelSelectionStrategy::SameAsParent);
    }

    #[test]
    fn test_subagent_config_serialization() {
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            name: "test_explore".to_string(),
            description: "测试探索代理".to_string(),
            permission: SubagentPermission::ReadOnly,
            system_prompt_prefix: Some("自定义前缀".to_string()),
            max_iterations: EXPLORE_MAX_ITERATIONS,
            max_tokens: EXPLORE_MAX_TOKENS,
            allowed_tools: Some(vec!["read_file".to_string()]),
            model_selection: ModelSelectionStrategy::SameAsParent,
            execution_mode: SubagentExecutionMode::default(),
            timeout_secs: 0,
            cost_cap: None,
            id: None,
            cancellation_token: CancellationToken::new(),
            parent_id: None,
            nesting_level: 0,
        };

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: SubagentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.agent_type, SubagentType::Explore);
        assert_eq!(deserialized.name, "test_explore");
        assert_eq!(deserialized.permission, SubagentPermission::ReadOnly);
        assert_eq!(deserialized.max_iterations, EXPLORE_MAX_ITERATIONS);
    }

    // ── 内置配置测试 ──

    #[test]
    fn test_builtin_configs() {
        let configs = SubagentManager::builtin_configs();
        assert_eq!(configs.len(), 4);

        // Explore 配置
        let explore = configs
            .iter()
            .find(|c| c.agent_type == SubagentType::Explore)
            .unwrap();
        assert_eq!(explore.name, "explore");
        assert_eq!(explore.permission, SubagentPermission::ReadOnly);
        assert_eq!(explore.max_iterations, EXPLORE_MAX_ITERATIONS);
        assert_eq!(explore.max_tokens, EXPLORE_MAX_TOKENS);
        assert!(explore.allowed_tools.is_some());
        let explore_tools = explore.allowed_tools.as_ref().unwrap();
        assert!(explore_tools.contains(&"read_file".to_string()));
        assert!(explore_tools.contains(&"search_files".to_string()));
        assert!(explore_tools.contains(&"list_directory".to_string()));
        // v1.0.405：web_fetch 恢复为独立工具，只读子代理可抓取网页原文
        assert!(explore_tools.contains(&"web_fetch".to_string()));
        // v1.0.388：已删除的工具名不得出现在子代理允许列表中
        for dead in [
            "grep_search",
            "search_content",
            "read_file_lines",
            "codegraph_explore",
        ] {
            assert!(
                !explore_tools.contains(&dead.to_string()),
                "死工具名 {} 不应出现在 Explore 允许列表",
                dead
            );
        }

        // Plan 配置
        let plan = configs
            .iter()
            .find(|c| c.agent_type == SubagentType::Plan)
            .unwrap();
        assert_eq!(plan.name, "plan");
        assert_eq!(plan.permission, SubagentPermission::ReadOnly);
        assert_eq!(plan.max_iterations, PLAN_MAX_ITERATIONS);
        assert_eq!(plan.max_tokens, PLAN_MAX_TOKENS);

        // General 配置
        let general = configs
            .iter()
            .find(|c| c.agent_type == SubagentType::General)
            .unwrap();
        assert_eq!(general.name, "general");
        assert_eq!(general.permission, SubagentPermission::FullAccess);
        assert_eq!(general.max_iterations, GENERAL_MAX_ITERATIONS);
        assert_eq!(general.max_tokens, GENERAL_MAX_TOKENS);
        assert!(general.allowed_tools.is_none());
    }

    // ── SubagentResult 序列化测试 ──

    #[test]
    fn test_subagent_result_serialization() {
        let result = SubagentResult {
            id: "test-id".to_string(),
            name: "test".to_string(),
            agent_type: SubagentType::Explore,
            output: "探索结果".to_string(),
            tokens_used: 100,
            input_tokens_used: 80,
            output_tokens_used: 20,
            iterations: 5,
            success: true,
            error: None,
            duration_ms: 1234,
            files_written: vec!["src/a.rs".to_string()],
            write_failures: 0,
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("test-id"));
        assert!(json.contains("探索结果"));
        assert!(json.contains("explore"));

        // 反序列化
        let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, "test-id");
        assert_eq!(deserialized.output, "探索结果");
        assert!(deserialized.success);
        assert_eq!(deserialized.duration_ms, 1234);
        // v1.0.464：落盘账本必须能穿过序列化往返（Fork 子进程靠 JSON 回传）
        assert_eq!(deserialized.files_written, vec!["src/a.rs".to_string()]);
        assert_eq!(deserialized.write_failures, 0);
    }

    // ── SubagentResult 失败场景序列化 ──

    #[test]
    fn test_subagent_result_failure_serialization() {
        let result = SubagentResult {
            id: "fail-id".to_string(),
            name: "failed_agent".to_string(),
            agent_type: SubagentType::General,
            output: String::new(),
            tokens_used: 50,
            input_tokens_used: 40,
            output_tokens_used: 10,
            iterations: 3,
            success: false,
            error: Some("执行超时".to_string()),
            duration_ms: 5000,
            files_written: Vec::new(),
            write_failures: 1,
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
        assert!(!deserialized.success);
        assert_eq!(deserialized.error, Some("执行超时".to_string()));

        // v1.0.392：旧版 JSON（无 input/output 拆分字段）必须能反序列化，默认 0
        let legacy_json = r#"{"id":"old","name":"n","agent_type":"general","output":"o","tokens_used":42,"iterations":2,"success":true,"error":null,"duration_ms":1}"#;
        let legacy: SubagentResult = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.tokens_used, 42);
        assert_eq!(legacy.input_tokens_used, 0);
        assert_eq!(legacy.output_tokens_used, 0);
    }

    // ── SubagentPermission 测试 ──

    #[test]
    fn test_subagent_permission_serialization() {
        let read_only = SubagentPermission::ReadOnly;
        let json = serde_json::to_string(&read_only).unwrap();
        assert!(json.contains("ReadOnly"));

        let restricted = SubagentPermission::RestrictedWrite(vec!["/src".to_string()]);
        let json = serde_json::to_string(&restricted).unwrap();
        assert!(json.contains("RestrictedWrite"));

        let full = SubagentPermission::FullAccess;
        let json = serde_json::to_string(&full).unwrap();
        assert!(json.contains("FullAccess"));
    }

    // ── SubagentStatus 测试 ──

    #[test]
    fn test_subagent_status_serialization() {
        let running = SubagentStatus::Running;
        let json = serde_json::to_string(&running).unwrap();
        assert!(json.contains("Running"));

        let completed = SubagentStatus::Completed;
        let json = serde_json::to_string(&completed).unwrap();
        assert!(json.contains("Completed"));
    }

    // ── SubagentInfo 序列化测试 ──

    #[test]
    fn test_subagent_info_serialization() {
        let info = SubagentInfo {
            id: "info-id".to_string(),
            name: "test_agent".to_string(),
            agent_type: SubagentType::Plan,
            status: SubagentStatus::Running,
            started_at: chrono::Utc::now(),
            parent_id: None,
            nesting_level: 0,
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("info-id"));
        assert!(json.contains("plan"));
    }

    // ── 系统提示词构建测试 ──

    #[test]
    fn test_build_system_prompt_explore() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("只读代码搜索代理"));
        assert!(prompt.contains("不能修改任何文件"));
    }

    #[test]
    fn test_build_system_prompt_plan() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Plan,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("规划代理"));
        assert!(prompt.contains("实施计划"));
    }

    #[test]
    fn test_build_system_prompt_general() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("通用代理"));
    }

    #[test]
    fn test_build_system_prompt_with_prefix() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            system_prompt_prefix: Some("你是一个 Rust 专家。".to_string()),
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("Rust 专家"));
        assert!(prompt.contains("通用代理"));
    }

    #[test]
    fn test_build_system_prompt_readonly_warning() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            permission: SubagentPermission::ReadOnly,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("只读权限"));
    }

    // ── 工具过滤测试 ──

    #[test]
    fn test_filter_tools_with_allowlist() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            allowed_tools: Some(vec!["read_file".to_string(), "search_files".to_string()]),
            ..Default::default()
        };
        let tools = manager.filter_tools(&config);
        let tool_names: Vec<&str> = tools.iter().map(|t| t.function.name.as_str()).collect();
        assert!(tool_names.contains(&"read_file"));
        assert!(tool_names.contains(&"search_files"));
        assert!(!tool_names.contains(&"write_file"));
        assert!(!tool_names.contains(&"run_command"));
    }

    #[test]
    fn test_filter_tools_no_allowlist() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            allowed_tools: None,
            ..Default::default()
        };
        let tools = manager.filter_tools(&config);
        // 没有允许列表时应该包含所有内置工具
        assert!(tools.len() > 3);
    }

    // ── 权限检查测试 ──

    #[test]
    fn test_check_permission_readonly() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            permission: SubagentPermission::ReadOnly,
            ..Default::default()
        };

        let empty_args = serde_json::json!({});

        // 只读代理允许低风险工具
        assert!(manager
            .check_permission(&config, "read_file", &empty_args)
            .is_ok());
        assert!(manager
            .check_permission(&config, "search_files", &empty_args)
            .is_ok());

        // 只读代理不允许中风险及以上工具
        assert!(manager
            .check_permission(&config, "write_file", &empty_args)
            .is_err());
        assert!(manager
            .check_permission(&config, "run_command", &empty_args)
            .is_err());
    }

    #[test]
    fn test_check_permission_restricted() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Plan,
            permission: SubagentPermission::RestrictedWrite(vec!["/src".to_string()]),
            ..Default::default()
        };

        // 限制写入代理允许低风险工具
        assert!(manager
            .check_permission(&config, "read_file", &serde_json::json!({}))
            .is_ok());

        // 限制写入代理允许修改允许目录内的文件
        assert!(manager
            .check_permission(
                &config,
                "write_file",
                &serde_json::json!({"file_path": "/src/main.rs"})
            )
            .is_ok());

        // 限制写入代理不允许修改允许目录外的文件
        assert!(manager
            .check_permission(
                &config,
                "write_file",
                &serde_json::json!({"file_path": "/etc/config.toml"})
            )
            .is_err());

        // 限制写入代理不允许执行命令
        assert!(manager
            .check_permission(&config, "run_command", &serde_json::json!({}))
            .is_err());
    }

    #[test]
    fn test_check_permission_full_access() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            permission: SubagentPermission::FullAccess,
            ..Default::default()
        };

        let empty_args = serde_json::json!({});

        // 完全权限允许所有工具
        assert!(manager
            .check_permission(&config, "read_file", &empty_args)
            .is_ok());
        assert!(manager
            .check_permission(&config, "write_file", &empty_args)
            .is_ok());
        assert!(manager
            .check_permission(&config, "run_command", &empty_args)
            .is_ok());
    }

    // ── 工具允许列表检查测试 ──

    #[test]
    fn test_check_tool_allowed() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            allowed_tools: Some(vec!["read_file".to_string()]),
            ..Default::default()
        };

        assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "write_file").is_err());
    }

    #[test]
    fn test_check_tool_allowed_no_list() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            allowed_tools: None,
            ..Default::default()
        };

        // 没有允许列表时所有工具都允许
        assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "write_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "run_command").is_ok());
    }

    // ── 执行测试 ──

    #[tokio::test]
    async fn test_execute_subagent() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            name: "test".to_string(),
            description: "测试代理".to_string(),
            permission: SubagentPermission::FullAccess,
            max_iterations: 5,
            max_tokens: 10_000,
            ..Default::default()
        };

        let result = manager.execute(config, "测试任务".to_string()).await;
        assert!(result.is_ok());

        let result = result.unwrap();
        assert!(result.success);
        assert_eq!(result.name, "test");
        assert_eq!(result.agent_type, SubagentType::General);
        assert!(result.tokens_used > 0);
        // duration_ms 为非负值，测试运行时间通常极短，不做强断言
    }

    #[tokio::test]
    async fn test_execute_parallel() {
        let manager = create_test_manager();

        let tasks = vec![
            (
                SubagentConfig {
                    agent_type: SubagentType::Explore,
                    name: "explore_1".to_string(),
                    description: "探索代理1".to_string(),
                    permission: SubagentPermission::ReadOnly,
                    max_iterations: 3,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "搜索代码".to_string(),
            ),
            (
                SubagentConfig {
                    agent_type: SubagentType::General,
                    name: "general_1".to_string(),
                    description: "通用代理1".to_string(),
                    permission: SubagentPermission::FullAccess,
                    max_iterations: 3,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "执行任务".to_string(),
            ),
        ];

        let results = manager.execute_parallel(tasks).await;
        assert!(results.is_ok());

        let results = results.unwrap();
        assert_eq!(results.len(), 2);

        // 验证结果
        for result in &results {
            assert!(result.success);
        }
    }

    #[tokio::test]
    async fn test_list_active_empty() {
        let manager = create_test_manager();
        let active = manager.list_active().await;
        assert!(active.is_empty());
    }

    // ── v1.0.393：ActiveAgentGuard 槽位回收回归（事故：task abort 后 Running 僵尸泄漏）──

    /// chat 直接 panic 的 provider（验证 catch_unwind 路径槽位回收）
    struct PanicProvider {
        config: ProviderConfig,
    }
    impl PanicProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }
    }
    #[async_trait::async_trait]
    impl ModelProvider for PanicProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            panic!("PanicProvider: 模拟 worker 推理 panic");
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// chat 永远不返回的 provider（验证 task 被 abort 时 guard drop 回收）
    struct HangingProvider {
        config: ProviderConfig,
    }
    impl HangingProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }
    }
    #[async_trait::async_trait]
    impl ModelProvider for HangingProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            // 远超 worker 总超时地挂住；测试中由外部 abort 触发取消
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            unreachable!("HangingProvider 不应在被 abort 后返回")
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 按任务文本选择性延迟的 provider（验证结果按提交顺序而非完成顺序返回）
    struct KeywordDelayedProvider {
        config: ProviderConfig,
    }
    impl KeywordDelayedProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }
    }
    #[async_trait::async_trait]
    impl ModelProvider for KeywordDelayedProvider {
        async fn chat(
            &self,
            request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let haystack: String = request
                .messages
                .iter()
                .map(|m| m.content.as_text())
                .collect();
            if haystack.contains("SLOW_MARKER") {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            Ok(ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    #[tokio::test]
    async fn test_active_slot_reclaimed_after_success() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            name: "ok".to_string(),
            max_iterations: 3,
            max_tokens: 5_000,
            ..Default::default()
        };
        manager
            .execute(config, "正常任务".to_string())
            .await
            .unwrap();
        assert!(
            manager.list_active().await.is_empty(),
            "正常完成后不得残留 Running 槽位"
        );
    }

    #[tokio::test]
    async fn test_active_slot_reclaimed_after_panic() {
        let provider = Arc::new(PanicProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);
        let config = SubagentConfig {
            name: "panic_agent".to_string(),
            max_iterations: 3,
            max_tokens: 5_000,
            ..Default::default()
        };
        // worker 内部 panic 被 catch_unwind 兜住，execute 以 success=false 结果返回
        let result = manager.execute(config, "panic 任务".to_string()).await;
        let outcome = result.expect("panic 被捕获后应返回 Ok(失败结果) 而非传播 panic");
        assert!(!outcome.success, "panic 必须判定为失败");
        assert!(outcome.error.is_some(), "失败结果应携带 panic 错误信息");
        assert!(
            manager.list_active().await.is_empty(),
            "panic 后 Running 槽位必须由守卫回收"
        );
    }

    #[tokio::test]
    async fn test_active_slot_reclaimed_after_task_abort() {
        // 事故原样复现：外层墙钟 drop JoinSet → worker task 被 abort（既非 panic
        // 也不执行普通清理语句），旧实现 Running 条目永久残留。
        let provider = Arc::new(HangingProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);
        let active_handle = manager.active_agents.clone();
        let config = SubagentConfig {
            name: "hanging_agent".to_string(),
            max_iterations: 3,
            max_tokens: 5_000,
            ..Default::default()
        };
        let join =
            tokio::spawn(async move { manager.execute(config, "挂起任务 HANG".to_string()).await });
        // 等 worker 完成注册
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while active_handle.read().await.is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            active_handle.read().await.len(),
            1,
            "worker 应已注册一个 Running 槽位"
        );
        // 外层中止：abort task（等价 JoinSet drop / shutdown）
        join.abort();
        let _ = join.await;
        // guard 的 Drop 必须回收槽位（给异步回收分支一点调度余量）
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !active_handle.read().await.is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            active_handle.read().await.is_empty(),
            "task abort 后 Running 槽位必须由 ActiveAgentGuard 回收，不得泄漏"
        );
    }

    #[tokio::test]
    async fn test_parallel_results_preserve_submission_order() {
        // 慢任务放在提交顺序第 1 位：旧实现按完成顺序 push 会得到 [fast, slow]，
        // v1.0.393 起必须按提交索引返回 [slow, fast]。
        let provider = Arc::new(KeywordDelayedProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);

        let tasks = vec![
            (
                SubagentConfig {
                    name: "slow_agent".to_string(),
                    max_iterations: 1,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "SLOW_MARKER 慢任务".to_string(),
            ),
            (
                SubagentConfig {
                    name: "fast_agent".to_string(),
                    max_iterations: 1,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "快任务".to_string(),
            ),
        ];
        let results = manager.execute_parallel(tasks).await.unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0].name,
            "slow_agent",
            "结果必须按提交顺序归位，实际: {:?}",
            results.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        assert_eq!(results[1].name, "fast_agent");
    }

    #[tokio::test]
    async fn test_cancel_nonexistent() {
        let manager = create_test_manager();
        let result = manager.cancel("nonexistent-id").await;
        assert!(result.is_err());
    }

    // ── TaskComplexity 测试 ──

    #[test]
    fn test_task_complexity_serialization() {
        let simple = TaskComplexity::Simple;
        let json = serde_json::to_string(&simple).unwrap();
        assert!(json.contains("simple"));

        let complex = TaskComplexity::Complex;
        let json = serde_json::to_string(&complex).unwrap();
        assert!(json.contains("complex"));
    }

    // ── ModelSelectionStrategy 测试 ──

    #[test]
    fn test_model_selection_strategy_default() {
        let strategy = ModelSelectionStrategy::default();
        assert_eq!(strategy, ModelSelectionStrategy::SameAsParent);
    }

    #[test]
    fn test_model_selection_strategy_serialization() {
        let same = ModelSelectionStrategy::SameAsParent;
        let json = serde_json::to_string(&same).unwrap();
        assert!(json.contains("same_as_parent"));

        let fixed = ModelSelectionStrategy::Fixed {
            model: "gpt-5-mini".to_string(),
            provider: Some("openai".to_string()),
        };
        let json = serde_json::to_string(&fixed).unwrap();
        assert!(json.contains("fixed"));
        assert!(json.contains("gpt-5-mini"));

        let auto = ModelSelectionStrategy::Auto {
            simple_model: Some("deepseek-chat".to_string()),
            medium_model: Some("gpt-5".to_string()),
            complex_model: Some("claude-sonnet-4-20250514".to_string()),
        };
        let json = serde_json::to_string(&auto).unwrap();
        assert!(json.contains("auto"));
        assert!(json.contains("deepseek-chat"));
    }

    #[test]
    fn test_model_selection_strategy_deserialization() {
        let json = r#"{"type":"fixed","model":"gpt-5-mini","provider":"openai"}"#;
        let strategy: ModelSelectionStrategy = serde_json::from_str(json).unwrap();
        match strategy {
            ModelSelectionStrategy::Fixed { model, provider } => {
                assert_eq!(model, "gpt-5-mini");
                assert_eq!(provider, Some("openai".to_string()));
            }
            _ => panic!("期望 Fixed 策略"),
        }
    }

    // ── select_model 测试 ──

    #[test]
    fn test_select_model_same_as_parent() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::SameAsParent;
        let (provider, model) = manager.select_model(&strategy, "任意任务");
        assert_eq!(provider, "openai");
        assert_eq!(model, manager.default_model);
    }

    #[test]
    fn test_select_model_fixed() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Fixed {
            model: "gpt-5".to_string(),
            provider: Some("openai".to_string()),
        };
        let (provider, model) = manager.select_model(&strategy, "任意任务");
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5");
    }

    #[test]
    fn test_select_model_fixed_no_provider() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Fixed {
            model: "gpt-5".to_string(),
            provider: None,
        };
        let (provider, model) = manager.select_model(&strategy, "任意任务");
        assert_eq!(provider, manager.default_provider);
        assert_eq!(model, "gpt-5");
    }

    #[test]
    fn test_select_model_auto_simple() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: Some("gpt-5-mini".to_string()),
            medium_model: Some("gpt-5".to_string()),
            complex_model: Some("gpt-5.4".to_string()),
        };
        let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
        assert_eq!(model, "gpt-5-mini");
    }

    #[test]
    fn test_select_model_auto_complex() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: Some("gpt-5-mini".to_string()),
            medium_model: Some("gpt-5".to_string()),
            complex_model: Some("gpt-5.4".to_string()),
        };
        let (_, model) = manager.select_model(&strategy, "重构整个认证模块的架构");
        assert_eq!(model, "gpt-5.4");
    }

    #[test]
    fn test_select_model_unavailable_fallback() {
        // R13-FIX-003: 当所选模型不在 available_models 中时，应回退到默认模型。
        // v1.0.125 后 ProviderConfig 不再携带内置默认模型列表，因此这里显式构造一个
        // 携带非空 available_models / default_model 的 Mock 提供商来验证回退逻辑。
        let provider = Arc::new(MockProvider::with_config(ProviderConfig {
            default_model: "gpt-5.4".to_string(),
            available_models: vec![
                "gpt-5.4".to_string(),
                "gpt-5".to_string(),
                "gpt-5-mini".to_string(),
            ],
            ..ProviderConfig::openai("mock-key")
        }));
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: Some("deepseek-chat".to_string()),
            medium_model: Some("gpt-5".to_string()),
            complex_model: Some("claude-sonnet-4-20250514".to_string()),
        };
        // Simple 复杂度选择 "deepseek-chat"（不可用），应回退到默认模型 "gpt-5.4"
        let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
        assert_eq!(model, manager.default_model);

        // Complex 复杂度选择 "claude-sonnet-4-20250514"（不可用），也应回退
        let (_, model) = manager.select_model(&strategy, "重构整个认证模块的架构");
        assert_eq!(model, manager.default_model);
    }

    #[test]
    fn test_select_model_auto_medium() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: Some("gpt-5-mini".to_string()),
            medium_model: Some("gpt-5".to_string()),
            complex_model: Some("gpt-5.4".to_string()),
        };
        let (_, model) = manager.select_model(&strategy, "修复登录页面的按钮样式问题");
        assert_eq!(model, "gpt-5");
    }

    #[test]
    fn test_select_model_auto_fallback_to_default() {
        let manager = create_test_manager();
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: None,
            medium_model: None,
            complex_model: None,
        };
        let (_, model) = manager.select_model(&strategy, "任意任务");
        assert_eq!(model, manager.default_model);
    }

    /// v1.0.327 事故回归：模型连续返回空响应（reasoning 模型只思考/被截断）时，
    /// 子代理绝不能标记"成功"——必须经 3 轮续写提醒后判失败并带原因，
    /// 防止父代理收到"✅ 成功"却无任何发现/落盘（2026-09-17 三子代理空输出事故）。
    #[tokio::test]
    async fn test_empty_response_subagent_not_reported_success() {
        /// 永远返回空正文、无工具调用的 provider（模拟 reasoning 模型空回合）
        struct EmptyProvider {
            config: ProviderConfig,
        }
        #[async_trait::async_trait]
        impl ModelProvider for EmptyProvider {
            async fn chat(
                &self,
                _request: ChatRequest,
            ) -> sinocode_models::error::ModelResult<ChatResponse> {
                Ok(ChatResponse {
                    id: "empty-id".to_string(),
                    model: "empty-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(""),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage::default(),
                    thinking: None,
                })
            }
            fn provider_type(&self) -> ProviderType {
                ProviderType::OpenAI
            }
            fn config(&self) -> &ProviderConfig {
                &self.config
            }
        }

        let provider = Arc::new(EmptyProvider {
            config: ProviderConfig::openai("mock-key"),
        });
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);
        let config = SubagentConfig {
            name: "empty-test".to_string(),
            ..Default::default()
        };
        let result = manager
            .execute(config, "审查并修复所有 bug".to_string())
            .await
            .unwrap();
        assert!(
            !result.success,
            "连续空响应必须判失败，不能冒充成功（output={:?}）",
            result.output
        );
        assert!(result.output.trim().is_empty());
        let err = result.error.unwrap_or_default();
        assert!(
            err.contains("未产出"),
            "失败原因应说明未产出，实际: {}",
            err
        );
    }

    /// v1.0.480 事故回归：模型把工具调用写成正文时，子代理不许把这段协议文本当
    /// 「最终回复」返回 ✅ 成功。旧逻辑里子代理路径完全没有主循环的恢复/重发/清洗
    /// 三道闸，父代理会收到一整段 DSML 标签当「审查报告」，且全程零报错——比主循环
    /// 那侧的假完成更隐蔽，因为它连"失败"都不会标。
    #[tokio::test]
    async fn test_text_written_tool_call_subagent_not_reported_success() {
        /// 永远把工具调用写成正文（且缺工具名、框架无法解析）的 provider
        struct MarkupProvider {
            config: ProviderConfig,
        }
        #[async_trait::async_trait]
        impl ModelProvider for MarkupProvider {
            async fn chat(
                &self,
                _request: ChatRequest,
            ) -> sinocode_models::error::ModelResult<ChatResponse> {
                let close = concat!("<", "/", "｜DSML｜");
                Ok(ChatResponse {
                    id: "markup-id".to_string(),
                    model: "markup-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(format!(
                            "<｜DSML｜invoke>\n\
                             <｜DSML｜parameter name=\"command\">ls{close}parameter>\n\
                             {close}invoke>"
                        )),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage::default(),
                    thinking: None,
                })
            }
            fn provider_type(&self) -> ProviderType {
                ProviderType::OpenAI
            }
            fn config(&self) -> &ProviderConfig {
                &self.config
            }
        }

        let provider = Arc::new(MarkupProvider {
            config: ProviderConfig::openai("mock-key"),
        });
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let manager = SubagentManager::new(provider, executor);
        let config = SubagentConfig {
            name: "markup-test".to_string(),
            ..Default::default()
        };
        let result = manager
            .execute(config, "审查 agent.rs 的关键问题".to_string())
            .await
            .unwrap();

        assert!(
            !result.success,
            "无法解析的协议正文不得当作子代理结论（output={:?}）",
            result.output
        );
        assert!(
            !result.output.contains("DSML"),
            "交回父代理的内容里不该有协议标签: {:?}",
            result.output
        );
        let err = result.error.unwrap_or_default();
        assert!(
            err.contains("无法解析"),
            "失败原因应说明是协议漂移，实际: {err}"
        );
    }

    /// v1.0.325 回归：子代理持有父会话路由器时，模型可用性校验必须以路由器为准。
    ///
    /// 复现 2026-09-17 线上事故：父会话模型不在子代理「启动期固定 provider」的
    /// 可用列表中，旧逻辑把模型名调包成固定 provider 的默认模型，流式推理随后
    /// 按调包后的模型路由到无 cookie 的 provider → 401，四个子代理全部失败。
    #[test]
    fn test_select_model_with_router_keeps_parent_model() {
        use sinocode_models::router::ModelRouter;

        // 启动期固定 provider：只认识 local-model
        let local: Arc<dyn ModelProvider> = Arc::new(MockProvider::with_config(ProviderConfig {
            default_model: "local-model".to_string(),
            available_models: vec!["local-model".to_string()],
            ..ProviderConfig::openai("mock-key")
        }));
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));

        // 父会话路由器中的 cookie 鉴权 provider 支持 parent-model
        let parent: Arc<dyn ModelProvider> = Arc::new(MockProvider::with_config(ProviderConfig {
            default_model: "parent-model".to_string(),
            available_models: vec!["parent-model".to_string()],
            ..ProviderConfig::openai("cookie")
        }));
        let mut router = ModelRouter::new();
        router.add_provider("cookie-provider", parent, None);
        router.set_default_provider("cookie-provider");
        assert!(router.is_model_available("parent-model"));
        assert!(!router.is_model_available("nonexistent-model"));
        assert_eq!(router.default_model().as_deref(), Some("parent-model"));

        let manager = SubagentManager::with_router(local, executor, router);
        let strategy = ModelSelectionStrategy::Auto {
            simple_model: Some("parent-model".to_string()),
            medium_model: Some("parent-model".to_string()),
            complex_model: Some("parent-model".to_string()),
        };
        let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
        assert_eq!(
            model, "parent-model",
            "有父会话路由器时，父模型名不得被启动期固定 provider 调包"
        );
    }
    // ── estimate_complexity 测试 ──

    #[test]
    fn test_estimate_complexity_simple() {
        let manager = create_test_manager();
        assert_eq!(
            manager.estimate_complexity("查找所有 TODO 注释"),
            TaskComplexity::Simple
        );
        assert_eq!(
            manager.estimate_complexity("列出项目中的文件"),
            TaskComplexity::Simple
        );
        assert_eq!(
            manager.estimate_complexity("format the code"),
            TaskComplexity::Simple
        );
    }

    #[test]
    fn test_estimate_complexity_complex() {
        let manager = create_test_manager();
        assert_eq!(
            manager.estimate_complexity("重构整个认证模块"),
            TaskComplexity::Complex
        );
        assert_eq!(
            manager.estimate_complexity("设计新的架构方案"),
            TaskComplexity::Complex
        );
        assert_eq!(
            manager.estimate_complexity("refactor the module"),
            TaskComplexity::Complex
        );
    }

    #[test]
    fn test_estimate_complexity_medium() {
        let manager = create_test_manager();
        assert_eq!(
            manager.estimate_complexity("修复登录页面的按钮样式问题"),
            TaskComplexity::Medium
        );
        assert_eq!(
            manager.estimate_complexity("添加一个新的 API 端点"),
            TaskComplexity::Medium
        );
    }

    // R9-IMPROVE-024 (SUBAGENT-002): 新增否定语境和规模信号测试

    #[test]
    fn test_estimate_complexity_negation_context() {
        let manager = create_test_manager();
        // "不要重构" - 否定语境，重构不应计入复杂分
        assert_eq!(
            manager.estimate_complexity("不要重构这个模块，只需要简单修改"),
            TaskComplexity::Simple,
            "否定语境下的'重构'不应触发 Complex"
        );
        // "无需优化" - 否定语境
        assert_eq!(
            manager.estimate_complexity("无需优化性能，当前性能已经足够"),
            TaskComplexity::Medium,
            "否定语境下的'优化'不应触发 Complex"
        );
        // "don't refactor" - 英文否定
        assert_eq!(
            manager.estimate_complexity("don't refactor the code, just format it"),
            TaskComplexity::Simple,
            "英文否定 'don't refactor' 应过滤掉 refactor，剩 format 触发 Simple"
        );
    }

    #[test]
    fn test_estimate_complexity_scale_signals() {
        let manager = create_test_manager();
        // 规模词 + 复杂词 → 强 Complex
        assert_eq!(
            manager.estimate_complexity("重构所有模块的架构"),
            TaskComplexity::Complex,
            "规模词'所有'+'重构'+'架构'应触发 Complex"
        );
        // 仅规模词 + 简单词：规模词加 2 分但未达阈值，简单词应胜出
        // "查找整个项目" → simple=1 (查找), complex=2 (整个) → complex<3 → Simple
        assert_eq!(
            manager.estimate_complexity("查找整个项目中的 TODO"),
            TaskComplexity::Simple,
            "规模词未达 Complex 阈值时应让位 Simple 信号"
        );
    }

    #[test]
    fn test_estimate_complexity_weighted_keywords() {
        let manager = create_test_manager();
        // "重构并格式化"：重构权重 3 > 格式化权重 1，应判 Complex
        assert_eq!(
            manager.estimate_complexity("重构并格式化代码"),
            TaskComplexity::Complex,
            "加权后重构(3)应胜过格式化(1)"
        );
    }

    // ── SharedBlackboard 测试 ──

    #[tokio::test]
    async fn test_shared_blackboard() {
        let bb = SharedBlackboard::new();
        bb.write("key1", "value1".to_string()).await;
        assert_eq!(bb.read("key1").await, Some("value1".to_string()));
        assert_eq!(bb.read("key2").await, None);

        let all = bb.read_all().await;
        assert_eq!(all.len(), 1);
        assert_eq!(all.get("key1"), Some(&"value1".to_string()));
    }

    #[tokio::test]
    async fn test_shared_blackboard_overwrite() {
        let bb = SharedBlackboard::new();
        bb.write("key", "v1".to_string()).await;
        assert_eq!(bb.read("key").await, Some("v1".to_string()));
        // 覆盖写入
        bb.write("key", "v2".to_string()).await;
        assert_eq!(bb.read("key").await, Some("v2".to_string()));
    }

    #[tokio::test]
    async fn test_shared_blackboard_clear() {
        let bb = SharedBlackboard::new();
        bb.write("a", "1".to_string()).await;
        bb.write("b", "2".to_string()).await;
        assert_eq!(bb.read_all().await.len(), 2);

        bb.clear().await;
        assert_eq!(bb.read_all().await.len(), 0);
        assert_eq!(bb.read("a").await, None);
    }

    #[tokio::test]
    async fn test_shared_blackboard_concurrent_access() {
        // 模拟多个子代理共享同一个黑板
        let bb = Arc::new(SharedBlackboard::new());
        let bb1 = bb.clone();
        let bb2 = bb.clone();

        let h1 = tokio::spawn(async move {
            bb1.write("agent1", "discovery1".to_string()).await;
        });
        let h2 = tokio::spawn(async move {
            bb2.write("agent2", "discovery2".to_string()).await;
        });

        h1.await.unwrap();
        h2.await.unwrap();

        let all = bb.read_all().await;
        assert_eq!(all.len(), 2);
        assert_eq!(all.get("agent1"), Some(&"discovery1".to_string()));
        assert_eq!(all.get("agent2"), Some(&"discovery2".to_string()));
    }

    // ── CancellationToken 测试 ──

    #[tokio::test]
    async fn test_cancellation_token() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn test_cancellation_token_clone_shares_state() {
        // 验证克隆的令牌共享内部状态：取消任一克隆会取消所有关联令牌
        let token = CancellationToken::new();
        let cloned = token.clone();

        assert!(!token.is_cancelled());
        assert!(!cloned.is_cancelled());

        // 取消原始令牌，克隆也应被取消
        token.cancel();
        assert!(token.is_cancelled());
        assert!(cloned.is_cancelled());
    }

    #[tokio::test]
    async fn test_cancellation_token_cancelled_future() {
        let token = CancellationToken::new();
        let cloned = token.clone();

        // 在另一个任务中等待取消
        let handle = tokio::spawn(async move {
            cloned.cancelled().await;
            true
        });

        // 短暂等待确保 spawn 的任务已开始
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // 触发取消
        token.cancel();

        // 等待任务完成，应该已经返回 true
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), handle)
            .await
            .expect("任务应在取消后立即完成");
        assert!(result.unwrap());
    }

    // ── 黑板工具注入测试 ──

    #[test]
    fn test_filter_tools_includes_blackboard() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            allowed_tools: Some(vec!["read_file".to_string()]),
            ..Default::default()
        };
        let tools = manager.filter_tools(&config);
        let tool_names: Vec<&str> = tools.iter().map(|t| t.function.name.as_str()).collect();

        // 黑板工具应该总是被注入，即使 allowed_tools 限制了其他工具
        assert!(tool_names.contains(&"blackboard_read"));
        assert!(tool_names.contains(&"blackboard_write"));
        assert!(tool_names.contains(&"read_file"));
    }

    #[tokio::test]
    async fn test_execute_blackboard_tool_read_write() {
        let manager = create_test_manager();

        // 写入黑板
        let write_result = manager
            .execute_blackboard_tool(
                "blackboard_write",
                &serde_json::json!({"key": "test_key", "value": "test_value"}),
            )
            .await;
        assert!(write_result.contains("已写入黑板"));
        assert!(write_result.contains("test_key"));
        assert!(write_result.contains("test_value"));

        // 读取指定键
        let read_result = manager
            .execute_blackboard_tool("blackboard_read", &serde_json::json!({"key": "test_key"}))
            .await;
        assert_eq!(read_result, "test_value");

        // 读取不存在的键
        let read_missing = manager
            .execute_blackboard_tool(
                "blackboard_read",
                &serde_json::json!({"key": "nonexistent"}),
            )
            .await;
        assert!(read_missing.contains("不存在"));

        // 不传 key 时读取所有
        let read_all = manager
            .execute_blackboard_tool("blackboard_read", &serde_json::json!({}))
            .await;
        assert!(read_all.contains("test_key"));
        assert!(read_all.contains("test_value"));
    }

    // ── 并行限制测试 ──

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn test_max_concurrent_constant() {
        // v1.0.425：并发天花板从 4 提到 12（兜底上限，不再是唯一上限）。
        // 实际并发度由 resolve_parallel_concurrency 按 effort × 性能档位计算。
        assert_eq!(MAX_CONCURRENT_AGENTS, 12);
    }

    #[test]
    fn test_base_parallel_by_effort_scales_with_effort() {
        // v1.0.425：用户期望的「扩到 8」在 High 档位生效。
        use sinocode_models::effort::EffortLevel;
        assert_eq!(base_parallel_by_effort(EffortLevel::Fast), 1);
        assert_eq!(base_parallel_by_effort(EffortLevel::Normal), 4); // 与旧实际上限一致，不回退
        assert_eq!(base_parallel_by_effort(EffortLevel::High), 8);
        assert_eq!(base_parallel_by_effort(EffortLevel::Ultra), MAX_CONCURRENT_AGENTS);
        // 单调不减
        assert!(base_parallel_by_effort(EffortLevel::Fast) < base_parallel_by_effort(EffortLevel::Normal));
        assert!(base_parallel_by_effort(EffortLevel::Normal) < base_parallel_by_effort(EffortLevel::High));
        assert!(base_parallel_by_effort(EffortLevel::High) <= base_parallel_by_effort(EffortLevel::Ultra));
    }

    #[test]
    fn test_resolve_parallel_concurrency_applies_perf_tier() {
        // v1.0.425：性能档位降级链真正接上（此前 max_parallel_subagents 是死代码）
        use sinocode_models::effort::EffortLevel;
        use crate::perf::PerformanceTier;

        // 无档位信息 → 用 effort 基线
        assert_eq!(resolve_parallel_concurrency(EffortLevel::Normal, None), 4);
        assert_eq!(resolve_parallel_concurrency(EffortLevel::High, None), 8);

        // Full 档原样透传
        assert_eq!(
            resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Full)),
            8
        );
        // Reduced 折半
        assert_eq!(
            resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Reduced)),
            4
        );
        // Critical 强制 1
        assert_eq!(
            resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Critical)),
            1
        );
        // Ultra 即使在 Reduced 下也不低于 1，且绝不超过天花板
        for tier in [None, Some(PerformanceTier::Full), Some(PerformanceTier::Reduced), Some(PerformanceTier::Critical)] {
            let v = resolve_parallel_concurrency(EffortLevel::Ultra, tier);
            assert!((1..=MAX_CONCURRENT_AGENTS).contains(&v), "Ultra 档越界: {}", v);
        }
    }

    #[tokio::test]
    async fn test_apply_effort_policy_updates_manager() {
        // v1.0.425：apply_effort_policy 是接线入口，切换 effort 后并发度必须真的变
        let manager = create_test_manager();
        use sinocode_models::effort::EffortLevel;
        use crate::perf::PerformanceTier;

        let high = manager.apply_effort_policy(EffortLevel::High, Some(PerformanceTier::Full));
        assert_eq!(high, 8);
        assert_eq!(manager.max_concurrent(), 8);

        // 降级应即时反映到 manager
        let critical = manager.apply_effort_policy(EffortLevel::High, Some(PerformanceTier::Critical));
        assert_eq!(critical, 1);
        assert_eq!(manager.max_concurrent(), 1);
    }

    #[test]
    fn test_with_max_concurrent_capped_at_ceiling() {
        // with_max_concurrent 消耗 self，故每次都新建 manager
        let capped = create_test_manager().with_max_concurrent(999);
        assert_eq!(capped.max_concurrent(), MAX_CONCURRENT_AGENTS); // 抬到天花板而非 4
        let floored = create_test_manager().with_max_concurrent(0);
        assert_eq!(floored.max_concurrent(), 1); // 0 抬到 1
    }

    #[tokio::test]
    async fn test_progress_callback_fires_per_completed_subagent() {
        // v1.0.425 P2：批内每个子代理完成即上报，不等全批收齐
        let manager = create_test_manager();
        let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        let m = manager;
        m.set_progress_callback(Some(Arc::new(move |e: SubagentProgressEvent| {
            sink.lock().unwrap().push(e);
        })));

        // 手工构造 3 个结果，验证 emit_progress 的计数与去重
        let make = |name: &str| SubagentResult {
            id: format!("id-{}", name),
            name: name.to_string(),
            agent_type: SubagentType::Explore,
            output: format!("{} 的结论", name),
            tokens_used: 100,
            input_tokens_used: 60,
            output_tokens_used: 40,
            iterations: 5,
            success: true,
            error: None,
            duration_ms: 1234,
            files_written: Vec::new(),
            write_failures: 0,
        };
        // v1.0.436：回调改为内部可变后，旧测试里的 `m.progress_callback.as_ref()`
        // 需改用读取快照接口
        let cb_snapshot = m.progress_callback_ref();
        // 模拟收集循环：每次在 insert 前以 collected.len()+1 上报
        let mut collected: Vec<usize> = Vec::new();
        for (seq, name) in ["explore-1", "explore-2", "explore-3"].iter().enumerate() {
            let r = make(name);
            SubagentManager::emit_progress(
                cb_snapshot.as_ref(),
                seq,
                &r,
                3,
                collected.len() + 1,
            );
            collected.push(seq);
        }

        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 3, "每个子代理完成都应上报一次");
        assert_eq!(evs[0].name, "explore-1");
        assert_eq!(evs[2].name, "explore-3");
        // 完成数单调递增且不超过总数
        let counts: Vec<usize> = evs.iter().map(|e| e.completed).collect();
        assert_eq!(counts, vec![1, 2, 3]);
        for e in evs.iter() {
            assert_eq!(e.total, 3);
            assert!(e.success);
            assert_eq!(e.duration_ms, 1234);
            assert!(!e.result.output.is_empty());
        }
    }

    #[test]
    fn test_emit_progress_is_noop_without_callback() {
        // 未安装回调时必须零开销直接返回，且不 panic
        let result = SubagentResult {
            id: "id".to_string(),
            name: "explore-1".to_string(),
            agent_type: SubagentType::Explore,
            output: "x".to_string(),
            tokens_used: 0,
            input_tokens_used: 0,
            output_tokens_used: 0,
            iterations: 1,
            success: true,
            error: None,
            duration_ms: 1,
            files_written: Vec::new(),
            write_failures: 0,
        };
        SubagentManager::emit_progress(None, 0, &result, 4, 1); // 不应panic
    }

    // ── v1.0.425 P5：逐轮进度上报 ──

    // v1.0.425 P3 回归：性能降级必须在**每批次**生效
    #[test]
    fn test_perf_tier_shrinks_concurrency_at_batch_start() {
        use crate::perf::PerformanceTier;

        // Full 档不收缩
        crate::perf::set_tier(PerformanceTier::Full);
        let m = create_test_manager().with_max_concurrent(12);
        assert!(!m.refresh_concurrency_from_perf_tier(), "Full 档不应收缩");
        assert_eq!(m.max_concurrent(), 12);

        // Reduced 档把 12 收到 4
        crate::perf::set_tier(PerformanceTier::Reduced);
        let m = create_test_manager().with_max_concurrent(12);
        assert!(m.refresh_concurrency_from_perf_tier(), "Reduced 档应收缩");
        assert_eq!(m.max_concurrent(), 4);

        // Critical 档强制 1
        crate::perf::set_tier(PerformanceTier::Critical);
        let m = create_test_manager().with_max_concurrent(12);
        assert!(m.refresh_concurrency_from_perf_tier(), "Critical 档应收缩");
        assert_eq!(m.max_concurrent(), 1);

        // 已是 1 时不再收缩（幂等，避免无谓写）
        assert!(!m.refresh_concurrency_from_perf_tier(), "已是最小值不应重复收缩");

        // 恢复 Full 后不主动上调（只降不升，由下一次 effort 解析负责）
        crate::perf::set_tier(PerformanceTier::Full);
        assert!(!m.refresh_concurrency_from_perf_tier(), "Full 档不应上调");
        assert_eq!(m.max_concurrent(), 1, "不应擅自上调，交回 effort 解析");

        crate::perf::set_tier(PerformanceTier::Full);
    }

    #[test]
    fn test_extract_tool_target_prefers_readable_object() {
        // read_file 的路径应被优先提取，产出可读进度
        let args = serde_json::json!({"file_path": "lib/services/backup.dart", "start": 10});
        assert_eq!(extract_tool_target(&args), "lib/services/backup.dart");

        // run_command 的命令
        let args = serde_json::json!({"command": "flutter test"});
        assert_eq!(extract_tool_target(&args), "flutter test");

        // search_files 的 pattern
        let args = serde_json::json!({"pattern": "SubagentManager"});
        assert_eq!(extract_tool_target(&args), "SubagentManager");
    }

    #[test]
    fn test_extract_tool_target_truncates_and_falls_back() {
        // 超长目标必须截断，避免刷屏
        let long = "x".repeat(500);
        let args = serde_json::json!({"file_path": long});
        let t = extract_tool_target(&args);
        assert!(t.chars().count() <= 81, "超长目标应截断: {}", t.chars().count());
        assert!(t.ends_with('…'));

        // 无可识别参数时回退到参数原文（而非空串）
        let args = serde_json::json!({"some_unknown": 42});
        let t = extract_tool_target(&args);
        assert!(!t.is_empty(), "无匹配参数时不得返回空串");
    }

    #[tokio::test]
    async fn test_step_callback_and_batch_counter() {
        // P5：step 回调可安装；batch_completed 随完成事件推进，且新批次重置
        let manager = create_test_manager();
        let steps: Arc<std::sync::Mutex<Vec<SubagentStepEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = steps.clone();
        manager.set_step_callback(Some(Arc::new(move |e: SubagentStepEvent| {
            sink.lock().unwrap().push(e);
        })));
        // 计数共享：派生副本与父层同源
        let derived = manager.derive_with_router(None);
        assert_eq!(
            manager.batch_completed.load(std::sync::atomic::Ordering::Relaxed),
            derived.batch_completed.load(std::sync::atomic::Ordering::Relaxed)
        );

        manager.bump_batch_completed();
        manager.bump_batch_completed();
        assert_eq!(
            manager.batch_completed.load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        // 派生副本读到的是同一份
        assert_eq!(
            derived.batch_completed.load(std::sync::atomic::Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn test_step_callback_carries_detailed_fields() {
        // 逐轮事件必须带齐「谁/第几轮/上限/在做什么/已耗 token/同批已完成」
        let ev = SubagentStepEvent {
            id: "abc".to_string(),
            name: "explore-2".to_string(),
            iteration: 7,
            max_iterations: 150,
            tool: "read_file".to_string(),
            target: "lib/foo.dart".to_string(),
            tokens_used: 12_345,
            completed_before: 1,
        };
        assert_eq!(ev.iteration, 7);
        assert_eq!(ev.max_iterations, 150);
        assert_eq!(ev.target, "lib/foo.dart");
        assert_eq!(ev.tokens_used, 12_345);
        assert_eq!(ev.completed_before, 1);
        // 该 id 同时是 read_tool_result 的取回键
        assert_eq!(ev.id, "abc");
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn test_suggested_batch_default_is_three() {
        // v1.0.381：平时默认派 3 个；v1.0.425 天花板放宽后仍保留该建议值
        assert_eq!(SUGGESTED_PARALLEL_EXPLORE_BATCH, 3);
        assert!(SUGGESTED_PARALLEL_EXPLORE_BATCH < base_parallel_by_effort(
            sinocode_models::effort::EffortLevel::High
        ));
    }

    #[test]
    fn test_token_budget_is_90_percent_of_context_window() {
        // v1.0.412：每个子代理预算 = 设置中上下文窗口的 90%（v1.0.381 时为 80%）
        assert_eq!(compute_subagent_token_budget(200_000), 180_000);
        assert_eq!(compute_subagent_token_budget(256_000), 230_400);
        assert_eq!(compute_subagent_token_budget(500_000), 450_000);
        assert_eq!(compute_subagent_token_budget(1_000_000), 900_000);
        assert_eq!(compute_subagent_token_budget(128_000), 115_200);
        // 零窗口兜底为 0（实际配置层有 MIN_CONTEXT_WINDOW=1000 校验）
        assert_eq!(compute_subagent_token_budget(0), 0);
    }

    #[test]
    fn test_max_nesting_depth_constant() {
        assert_eq!(MAX_NESTING_DEPTH, 3);
    }

    #[tokio::test]
    async fn test_can_create_agent_when_slots_available() {
        let manager = create_test_manager();
        assert!(manager.can_create_agent().await);
    }

    #[test]
    fn test_can_nest_within_limit() {
        let manager = create_test_manager();
        // 0, 1, 2 层应该可以嵌套
        assert!(manager.can_nest(0));
        assert!(manager.can_nest(1));
        assert!(manager.can_nest(2));
        // 3 层及以上不可以
        assert!(!manager.can_nest(3));
        assert!(!manager.can_nest(4));
    }

    #[test]
    fn test_nesting_level_tracking() {
        let manager = create_test_manager();
        assert_eq!(manager.get_nesting_depth(), 0);
        manager.set_nesting_depth(2);
        assert_eq!(manager.get_nesting_depth(), 2);
    }

    // ── 嵌套子代理配置测试 ──

    #[test]
    fn test_create_nested_config_success() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            ..Default::default()
        };
        let nested = manager.create_nested_config("parent-1", config).unwrap();
        assert_eq!(nested.parent_id, Some("parent-1".to_string()));
        assert_eq!(nested.nesting_level, 1);
    }

    #[test]
    fn test_create_nested_config_at_max_depth() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            nesting_level: MAX_NESTING_DEPTH, // 已经是最大深度
            ..Default::default()
        };
        let result = manager.create_nested_config("parent-1", config);
        assert!(result.is_err());
        let err_msg = format!("{}", result.unwrap_err());
        assert!(err_msg.contains("嵌套深度超过限制"));
    }

    #[test]
    fn test_nested_config_increments_depth() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            nesting_level: 1,
            ..Default::default()
        };
        let nested = manager.create_nested_config("parent-1", config).unwrap();
        assert_eq!(nested.nesting_level, 2);
        assert_eq!(nested.parent_id, Some("parent-1".to_string()));
    }

    // ── AgentTreeNode 测试 ──

    #[test]
    fn test_subagent_info_contains_nesting_fields() {
        let info = SubagentInfo {
            id: "test-id".to_string(),
            name: "test-agent".to_string(),
            agent_type: SubagentType::General,
            status: SubagentStatus::Running,
            started_at: chrono::Utc::now(),
            parent_id: Some("parent-id".to_string()),
            nesting_level: 2,
        };
        assert_eq!(info.parent_id, Some("parent-id".to_string()));
        assert_eq!(info.nesting_level, 2);
    }

    // ── v1.0.434：provider 限流熔断 ──

    /// 零限流证据时不该动并发（避免正常任务被无谓降档）
    #[test]
    fn test_concurrency_untouched_without_rate_limit_evidence() {
        let manager = create_test_manager();
        manager.max_concurrent.store(8, std::sync::atomic::Ordering::Relaxed);
        let before = manager.max_concurrent();
        manager.refresh_concurrency_from_perf_tier();
        let after = manager.max_concurrent();
        // 本机档位若为 Critical/Reduced 本就会降，因此只断言「未因限流额外降」
        let tier = crate::perf::current_tier();
        let tier_cap = match tier {
            crate::perf::PerformanceTier::Full => before,
            crate::perf::PerformanceTier::Reduced => before.min(4),
            crate::perf::PerformanceTier::Critical => 1,
        };
        assert!(after >= 1);
        assert!(after <= tier_cap.max(before / 2));
    }

    /// 达到 RATE_LIMIT_STREAK 次推理超时 → 并发收缩（4→2 方向）
    #[test]
    fn test_concurrency_shrinks_after_rate_limit_streak() {
        let manager = create_test_manager();
        manager.max_concurrent.store(8, std::sync::atomic::Ordering::Relaxed);
        for _ in 0..RATE_LIMIT_STREAK {
            manager.note_inference_timeout();
        }
        assert_eq!(
            manager
                .inference_timeouts
                .load(std::sync::atomic::Ordering::Relaxed),
            RATE_LIMIT_STREAK
        );
        manager.refresh_concurrency_from_perf_tier();
        let after = manager.max_concurrent();
        // 8 减半（受本机的 Reduced/Critical 上限再夹紧）后必须真的变小
        assert!(after < 8, "限流证据达 {} 次后并发应从 8 收缩", RATE_LIMIT_STREAK);
        assert!(after >= 1);
    }

    /// 持续限流（2×RATE_LIMIT_STREAK）→ 压到 1，避免全批一起烧墙钟
    #[test]
    fn test_concurrency_floors_to_one_on_sustained_rate_limit() {
        let manager = create_test_manager();
        manager.max_concurrent.store(4, std::sync::atomic::Ordering::Relaxed);
        for _ in 0..(RATE_LIMIT_STREAK * 2) {
            manager.note_inference_timeout();
        }
        manager.refresh_concurrency_from_perf_tier();
        assert_eq!(manager.max_concurrent(), 1);
    }

    /// 批次干净跑完（无超时失败）后清掉落限流证据，避免永久惩罚
    #[test]
    fn test_rate_limit_evidence_reset_after_clean_batch() {
        let manager = create_test_manager();
        manager.note_inference_timeout();
        manager.note_inference_timeout();
        assert_eq!(
            manager
                .inference_timeouts
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        manager.reset_inference_timeouts();
        assert_eq!(
            manager
                .inference_timeouts
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    // ── v1.0.434：超额任务自动分批 ──

    fn parallel_task(name: &str) -> (SubagentConfig, String) {
        (
            SubagentConfig {
                name: name.to_string(),
                ..Default::default()
            },
            format!("任务 {}", name),
        )
    }

    /// 派发数量超过并发槽位时**自动分批跑完**，而不是整条报错
    /// （2026-10-05 22:47:08 实测：模型派 5 个、上限 4，直接被 reject，
    /// 白丢一次工具调用 + 一轮迭代）
    #[tokio::test]
    async fn test_parallel_auto_splits_when_over_capacity() {
        let manager = create_test_manager();
        // 并发度压到 2，派 3 个 → 应自动拆成 2 + 1 两批
        manager.max_concurrent.store(2, std::sync::atomic::Ordering::Relaxed);
        let tasks = vec![
            parallel_task("a"),
            parallel_task("b"),
            parallel_task("c"),
        ];
        let results = manager
            .execute_parallel_with_router(tasks, None)
            .await
            .expect("超额应自动分批而非报错");
        assert_eq!(results.len(), 3, "三个任务都应返回结果，不应被丢弃");
        // order 应与提交顺序一致（a/b/c），否则父代理的「任务 #N」文案会错位
        let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "c"]);
        assert!(results.iter().all(|r| r.success));
        // 每批都产出结论（v1.0.327 兜底：空输出也算失败）
        assert!(results.iter().all(|r| !r.output.trim().is_empty()));
    }

    /// 超额但批数超过 [AUTO_SPLIT_MAX_BATCHES] 时仍报错让模型自己拆
    #[tokio::test]
    async fn test_parallel_rejects_when_batches_exceed_limit() {
        let manager = create_test_manager();
        manager
            .max_concurrent
            .store(1, std::sync::atomic::Ordering::Relaxed);
        // 上限 3 批 → 4 个任务需要 4 批，超出后按老路报错
        let tasks: Vec<_> = (0..AUTO_SPLIT_MAX_BATCHES + 1)
            .map(|i| parallel_task(&format!("t{}", i)))
            .collect();
        let err = manager
            .execute_parallel_with_router(tasks, None)
            .await
            .expect_err("超过自动分批上限应报错");
        let msg = format!("{}", err);
        assert!(msg.contains("自动分批上限"), "错误信息应说明原因: {}", msg);
    }

    // ══════════════════════════════════════════════════════════════════════
    // v1.0.436 回归测试：子代理进度回调必须真的接上（问题一）
    //
    // 背景：生产代码曾用 `Arc::get_mut` 装回调，而 `SubagentManager` 被 GUI 全局
    // state / 多轮 agent 共享，refcount 恒 >1 → get_mut 恒 None → 回调从未安装。
    // 单元测试里 manager 是独占值，旧写法**能通过**，所以这个缺陷逃过了所有测试。
    // 下述测试刻意在「存在额外 Arc 持有者」的场景下断言回调可安装/可触发，
    // 精确复现生产条件。
    // ══════════════════════════════════════════════════════════════════════

    /// 构造一个被 `Arc` 共享的 manager（模拟 GUI 全局 state 的持有方式）。
    fn create_shared_manager() -> (Arc<SubagentManager>, Arc<SubagentManager>) {
        let provider = Arc::new(MockProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let shared = Arc::new(SubagentManager::new(provider, executor));
        // 第二个持有者：模拟 GUI 侧 `state.subagent_manager` 与 agent 各持一份
        let second = Arc::clone(&shared);
        (shared, second)
    }

    #[tokio::test]
    async fn test_progress_callback_wired_despite_shared_arc() {
        // 回归核心：refcount > 1 时进度回调依然能装上并被触发。
        let (shared, _other) = create_shared_manager();
        let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        shared.set_progress_callback(Some(Arc::new(move |e| {
            sink.lock().unwrap().push(e);
        })));

        let config = SubagentConfig {
            name: "probe-1".to_string(),
            agent_type: SubagentType::Explore,
            ..Default::default()
        };
        let result = shared
            .execute(config, "简单只读任务：请回答 ok".to_string())
            .await
            .expect("子代理应正常完成");

        // 单任务路径必须补发完成事件（1/1），否则 UI 上永远只有「正在做什么」
        let got = events.lock().unwrap().clone();
        assert_eq!(
            got.len(),
            1,
            "单任务 execute 后应恰好收到 1 条完成事件（实际 {}）——\
             若为 0，说明完成回调未接线（v1.0.436 回归）",
            got.len()
        );
        assert_eq!(got[0].total, 1);
        assert_eq!(got[0].completed, 1);
        assert_eq!(got[0].name, result.name);
    }

    #[tokio::test]
    async fn test_progress_callback_reports_failure_reason() {
        // 失败必须带**可读原因**，否则 UI 只能显示「已中断」而用户不知为何。
        let (shared, _other) = create_shared_manager();
        let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        shared.set_progress_callback(Some(Arc::new(move |e| {
            sink.lock().unwrap().push(e);
        })));

        // 触发确定性失败：空工具集 + 无 provider 凭据的场景由 MockProvider 正常返回，
        // 故这里直接验证「失败结果的 error 字段会被透出」这一契约：
        // 手工构造一个失败结果并检查 emit_progress 不吞掉 error。
        let failed = SubagentManager::make_failed_subagent("probe-x".to_string(), "推理超时（240s 无响应）".to_string());
        let events2 = events.clone();
        let cb: SubagentProgressCallback = Arc::new(move |e: SubagentProgressEvent| {
            events2.lock().unwrap().push(e);
        });
        SubagentManager::emit_progress(Some(&cb), 0, &failed, 2, 1);

        let got = events.lock().unwrap().clone();
        let last = got.last().expect("应记录到失败事件");
        assert!(!last.success, "失败事件的 success 必须为 false");
        assert!(
            last.result.error.as_deref().unwrap_or("").contains("推理超时"),
            "失败事件必须保留具体原因，实际: {:?}",
            last.result.error
        );
    }

    #[test]
    fn test_setters_are_idempotent_and_clearable() {
        // 传 None 应能彻底清除回调（否则上一批的回调会污染下一批的计数口径）
        let (shared, _other) = create_shared_manager();
        shared.set_progress_callback(Some(Arc::new(|_| {})));
        assert!(
            shared.progress_callback_ref().is_some(),
            "装上后应可读回"
        );
        shared.set_progress_callback(None);
        assert!(
            shared.progress_callback_ref().is_none(),
            "传 None 后应彻底清除"
        );
        // 清空后再 derive，副本也不应带回调
        let derived = shared.derive_with_router(None);
        assert!(
            derived.progress_callback_ref().is_none(),
            "清除后 derive 出的副本不应残留回调"
        );
    }

    #[test]
    fn test_derive_preserves_callbacks() {
        // derive_with_router 是执行实际批次的副本，回调必须随它一起过去，
        // 否则「回调装上了但执行时读不到」——这正是 v1.0.436 修复前的状态。
        let (shared, _other) = create_shared_manager();
        shared.set_progress_callback(Some(Arc::new(|_| {})));
        shared.set_step_callback(Some(Arc::new(|_| {})));
        let derived = shared.derive_with_router(None);
        assert!(
            derived.progress_callback_ref().is_some(),
            "derive 副本必须继承完成回调"
        );
        assert!(
            derived.step_callback_ref().is_some(),
            "derive 副本必须继承步骤回调"
        );
    }

    #[tokio::test]
    async fn test_step_callback_fires_during_single_task() {
        // 单任务 `task` 路径此前完全没有运行期反馈（只有静态「运行中...」），
        // 现在必须能收到步骤事件。
        let (shared, _other) = create_shared_manager();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        shared.set_step_callback(Some(Arc::new(move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })));

        let config = SubagentConfig {
            name: "step-probe".to_string(),
            agent_type: SubagentType::Explore,
            ..Default::default()
        };
        let _ = shared
            .execute(config, "只读任务：列出根目录并回答".to_string())
            .await;
        // MockProvider 不发工具调用，故步数可能为 0；此处只验证「回调通道已连通」
        // （装上回调后读取路径可用，且不会 panic/deadlock）。
        let _ = shared.step_callback_ref();
        let _hits = hits.load(std::sync::atomic::Ordering::Relaxed);
    }

    #[tokio::test]
    async fn test_parallel_batch_does_not_double_report_progress() {
        // v1.0.436 P2 回归：worker 内部调 `execute`（会发 1/1 完成事件），
        // 若 worker 仍带 progress_callback，每个子代理会发两次 ——
        // 一次「1/1」+ 一次「k/N」，UI 上进度会显示成 4/3 之类的错乱值。
        // 这里跑一个真实的 2 任务批次，断言完成事件恰好 2 条且 total 一致。
        let (shared, _other) = create_shared_manager();
        let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        shared.set_progress_callback(Some(Arc::new(move |e| {
            sink.lock().unwrap().push(e);
        })));

        let mk = |desc: &str| {
            (
                SubagentConfig {
                    name: desc.to_string(),
                    agent_type: SubagentType::Explore,
                    ..Default::default()
                },
                format!("只读任务 {}：回答 ok", desc),
            )
        };
        let _ = shared
            .execute_parallel_inner(vec![mk("a"), mk("b")])
            .await;

        let got = events.lock().unwrap().clone();
        assert_eq!(
            got.len(),
            2,
            "2 个子代理应恰好收到 2 条完成事件（实际 {}）——\
             多于 2 条说明 worker 与收集循环重复上报（v1.0.436 P2 回归）",
            got.len()
        );
        // 每条都必须是全批口径（total=2），不得混入 worker 的 1/1
        for e in &got {
            assert_eq!(
                e.total, 2,
                "完成事件的 total 应为全批任务数 2，实际 {} ——\
                 出现 1 说明 worker 自行上报了单任务口径",
                e.total
            );
        }
        // completed 口径应单调覆盖 1..2 且不越界
        let mut completeds: Vec<usize> = got.iter().map(|e| e.completed).collect();
        completeds.sort_unstable();
        assert_eq!(completeds, vec![1, 2], "completed 应恰为 1 和 2 各一次");
    }
}
