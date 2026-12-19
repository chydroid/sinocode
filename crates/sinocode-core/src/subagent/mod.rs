// =============================================================================
// SinoCode Core - Subagent 子代理系统
// =============================================================================
// 参考 Subagent 架构设计：
// - 子代理是拥有独立上下文窗口的隔离 Agent 实例
// - 子代理从零开始，不继承主对话历史
// - 多个子代理可以并行执行
// - 子代理完成后只返回相关结果给主对话
// - 子代理可以有不同权限（只读/完全编辑）
// - 内置子代理类型：Explore（只读搜索）、Plan（研究后规划）、General（通用多步任务）
// =============================================================================

use crate::convert::tool_to_definition;
use crate::error::{CoreError, CoreResult};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatResponse, ChatStreamChunk, Choice, FunctionCall, ToolCall,
    ToolDefinition, Usage,
};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::types::{RiskLevel, Tool, ToolCategory};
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
/// `TOOL_PHASE_WALL_SECS`（8h10m）：批次超时后立即返回——已完成 worker 的结果
/// 原样保留，未完成 worker 标记超时失败，而不是让外层硬闸把整个工具阶段
/// （含前序已完成结果）一起丢弃。v1.0.412：配合迭代上限 150 轮 / 预算 90%，
/// v1.0.649：1200s → 1800s；2026-12-17：1800s → 3600s（全项目审计/重构实测
/// 30 分钟仍会在迭代与 token 未触顶时被墙钟截断；1800s 超时记录保存在
/// .gitignore 排除的本地取证文档中，仓库内无可链接文件，故不再给出路径）。
/// 配合「同轮只允许一次 fan-out 调用」约束，单轮工具阶段子代理最多占用 3600s；
/// 外层工具阶段兜底现为 8h10m，留有充足余量。
pub const SUBAGENT_BATCH_WALL_SECS: u64 = 3600;

/// 流式推理相邻两个 chunk 之间的最大静默间隔（秒）。
/// 超过即判定网关半死/连接静默断开，本次推理提前失败而不是烧满 worker 总超时。
/// 持续输出（含长思考）的推理不受此限制。
pub const SUBAGENT_CHUNK_IDLE_SECS: u64 = 180;

/// Inline worker 单个工具执行的独立墙钟（秒）。超时只判该工具失败，
/// worker 继续下一轮迭代（不杀整个子代理）。v1.0.649：300s → 360s。
pub const SUBAGENT_TOOL_TIMEOUT_SECS: u64 = 360;

/// 并行批次的外部作用域：跨波 / 跨自动分批共享的墙钟截止与进度口径。
///
/// 默认值（[`Default`]）等价于历史行为：`deadline = None`（每个批次各自享有
/// `SUBAGENT_BATCH_WALL_SECS`）、进度按本次调用的任务数上报。
///
/// 分波调度（`agent::collect_subagent_batch`）会把**整批**的截止时刻与总任务数
/// 传进来，解决两个问题：
/// 1. 每波各自重建批墙钟会线性叠加（N 波 × 3600s），一旦顶穿外层异步
///    等待（`SUBAGENT_BATCH_MAX_WAIT_SECS`），聚合结果整批丢失；
/// 2. 进度以「本波任务数」为分母，先上报 3/3 再上报 1/2，前端看到进度回退。
#[derive(Debug, Clone, Copy, Default)]
pub struct ParallelBatchScope {
    /// 整批（含所有波次与自动分批）的墙钟截止时刻；`None` = 本批独立计时
    pub deadline: Option<std::time::Instant>,
    /// 进度上报的起始已完成数（前序波次已收口的任务数）
    pub progress_offset: usize,
    /// 进度上报的分母（整批任务数）；0 = 使用本次调用的任务数
    pub progress_total: usize,
}

// 超时预算护栏（编译期断言）：批墙钟必须为父会话工具阶段外层兜底
// （`crate::agent::TOOL_PHASE_WALL_SECS`，8h10m）留出至少 600s 余量，
// 配合「同轮只允许一次 fan-out」约束，杜绝预算倒挂。
const _: () = assert!(SUBAGENT_BATCH_WALL_SECS > 0);
const _: () = assert!(SUBAGENT_BATCH_WALL_SECS + 600 <= crate::agent::TOOL_PHASE_WALL_SECS);
const _: () = assert!(SUBAGENT_CHUNK_IDLE_SECS > 0);
const _: () = assert!(SUBAGENT_TOOL_TIMEOUT_SECS > 0);

/// v1.0.670：给子代理失败原因加「分类 + 可执行下一步」（纯函数，幂等）。
///
/// # 为什么需要
/// 父代理看到子代理失败时，唯一的信息就是 `error` 文本。此前它只是一句
/// 「推理超时/无响应」或原样的 provider 报错，父代理据此**原样整批重派**，随后再次
/// 限流、再次超时（2026-12-17 会话 `session_202612172137472360001` 与 2026-12-18
/// 批量任务实证）。这里不加协议字段、不改成功判定，只在文案前标 `[分类]`、后接一句
/// 该做什么：限流→缩小并发/等待；超时→拆小任务；鉴权→先修凭据；参数→按点名字段
/// 修正；取消→不要重派。
///
/// 幂等：已带 `[分类]` 前缀的文案原样返回，重复经过两个调用点也不会叠前缀。
pub fn enrich_failure_reason(message: &str) -> String {
    let raw = message.trim();
    if raw.is_empty() || raw.starts_with('[') {
        return message.to_string();
    }
    let lower = raw.to_lowercase();
    let (class, hint) = if ["429", "rate limit", "限流", "too many requests", "quota"]
        .iter()
        .any(|k| lower.contains(k))
    {
        (
            "限流",
            "建议：不要立刻整批重派；先缩小任务数（一次 1~2 个）或等 1~2 分钟再试，\
             必要时降低并发档位。",
        )
    } else if ["推理超时", "无响应", "timed out", "timeout", "静默"]
        .iter()
        .any(|k| lower.contains(k))
    {
        (
            "超时",
            "建议：把该子任务拆小（限定目录/文件数）后重派，或用 run_command 起后台作业\
             再轮询；同一参数原样重派大概率再次超时。",
        )
    } else if ["401", "403", "auth", "unauthorized", "api key", "鉴权"]
        .iter()
        .any(|k| lower.contains(k))
    {
        (
            "鉴权",
            "建议：检查该 provider 的 API Key / 冷却状态，换用可用模型或修复凭据后再派；\
             原样重派不会自行恢复。",
        )
    } else if ["400", "invalid", "not supported", "mode is required"]
        .iter()
        .any(|k| lower.contains(k))
    {
        (
            "参数",
            "建议：按错误里点名的字段/取值域修正参数后重试，不要原样重派（服务端会稳定拒绝）。",
        )
    } else if lower.contains("取消") || lower.contains("cancel") {
        (
            "取消",
            "建议：这是用户或批次预算触发的中止，无需重派同一任务；确需结果时先征询用户。",
        )
    } else {
        return message.to_string();
    };
    format!("[{}] {} {}", class, raw, hint)
}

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

// 保持旧常量名作为 deprecated alias，让旧代码不会立刻编译挂（agent/ 里还有多处硬引用）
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
    const TASKS_KEYS: [&str; 6] = [
        "tasks",
        "agents",
        "task_list",
        "subtasks",
        "parameter_tasks",
        "parameter=tasks",
    ];
    if TASKS_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return None;
    }
    let prompt = first_string_field(obj, &SUBAGENT_PROMPT_KEYS)
        .or_else(|| first_string_field(obj, &SUBAGENT_PROMPT_FALLBACK_KEYS))?;
    let mut task = serde_json::Map::new();
    task.insert("prompt".to_string(), serde_json::Value::String(prompt));
    if let Some(description) = first_string_field(obj, &SUBAGENT_DESCRIPTION_KEYS) {
        task.insert(
            "description".to_string(),
            serde_json::Value::String(description),
        );
    }
    if let Some(agent_type) = first_string_field(obj, &SUBAGENT_AGENT_TYPE_KEYS) {
        task.insert(
            "agent_type".to_string(),
            serde_json::Value::String(agent_type),
        );
    }
    Some(vec![serde_json::Value::Object(task)])
}

/// 子任务对象允许的字段别名（Claude Code / 其他框架风格 → 规范字段）。
const SUBAGENT_PROMPT_KEYS: [&str; 6] =
    ["prompt", "instruction", "task", "query", "input", "content"];
const SUBAGENT_DESCRIPTION_KEYS: [&str; 5] = ["description", "brief", "title", "intent", "area"];
/// 「无 prompt 时可当指令用」的兜底字段。
///
/// 只收 `brief`：Claude Code 风格里 `description` 是三五字的短标签，拿来当指令
/// 会让子代理失去方向；而 `brief` 在实测会话里本身就是完整任务描述。
const SUBAGENT_PROMPT_FALLBACK_KEYS: [&str; 1] = ["brief"];
const SUBAGENT_AGENT_TYPE_KEYS: [&str; 3] = ["agent_type", "subagent_type", "type"];

fn first_string_field(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
}

/// 把单个子任务规整为宿主使用的规范对象。
///
/// 除了字符串元素，还接受其它框架常见的字段名（实测弱模型会给出
/// `{"brief": "...", "instruction": "...", "name": "general"}`）：
/// - `instruction` / `task` / `query` / `input` / `content` → `prompt`
/// - `brief` / `title` / `intent` → `description`
/// - `subagent_type` / `type`；`name` 为已知代理类型时 → `agent_type`
fn normalize_parallel_task(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::String(s) => serde_json::json!({ "prompt": s }),
        serde_json::Value::Object(mut obj) => {
            if !obj.contains_key("prompt") {
                // 【会话实证 2026-10-27】模型给出 `{brief, area, type}`（无 prompt /
                // instruction），brief 本身就写满了完整指令，却因「缺少必需参数 prompt」
                // 整批失败。这里允许 brief 兜底为 prompt（description 是短标签，不收）。
                if let Some(prompt) = first_string_field(&obj, &SUBAGENT_PROMPT_KEYS)
                    .or_else(|| first_string_field(&obj, &SUBAGENT_PROMPT_FALLBACK_KEYS))
                {
                    obj.insert("prompt".to_string(), serde_json::Value::String(prompt));
                }
            }
            if !obj.contains_key("description") {
                if let Some(description) = first_string_field(&obj, &SUBAGENT_DESCRIPTION_KEYS) {
                    obj.insert(
                        "description".to_string(),
                        serde_json::Value::String(description),
                    );
                }
            }
            if !obj.contains_key("agent_type") {
                let agent_type =
                    first_string_field(&obj, &SUBAGENT_AGENT_TYPE_KEYS).or_else(|| {
                        obj.get("name")
                            .and_then(|v| v.as_str())
                            .filter(|n| {
                                matches!(
                                    n.to_ascii_lowercase().as_str(),
                                    "general" | "explore" | "plan"
                                )
                            })
                            .map(str::to_string)
                    });
                if let Some(agent_type) = agent_type {
                    obj.insert(
                        "agent_type".to_string(),
                        serde_json::Value::String(agent_type),
                    );
                }
            }
            // 名称不是代理类型时，作为描述兜底
            if !obj.contains_key("description") {
                if let Some(name) = obj.get("name").and_then(|v| v.as_str()) {
                    obj.insert(
                        "description".to_string(),
                        serde_json::Value::String(name.to_string()),
                    );
                }
            }
            serde_json::Value::Object(obj)
        }
        other => other,
    }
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
/// 1. 识别 `tasks` / `agents` / `task_list` / `subtasks` / `parameter_tasks` /
///    `parameter=tasks`（2026-10-21 会话实测模型用 `agents` 且值为字符串化数组）；
/// 2. 值为 JSON 字符串时尝试二次 parse；
/// 3. 无 tasks 类键但顶层含 `prompt`/`instruction` 时，自动包成单元素数组
///    （见 [`normalize_flat_subagent_args`]）；
/// 4. 数组元素为字符串时，规整为 `{"prompt": s}`（模型有时直接给任务名列表）；
/// 5. 数组元素对象使用 `instruction`/`brief`/`name` 等别名时，映射到
///    `prompt`/`description`/`agent_type`（见 [`normalize_parallel_task`]）。
///
/// 成功返回规整后的元素数组；失败返回面向模型的中文原因（调用方包成
/// `ToolError::InvalidArguments`）。
pub fn parse_parallel_tasks(args: &serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
    const TASKS_KEYS: [&str; 6] = [
        "tasks",
        "agents",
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

    // 元素级容错：字符串 → prompt；对象字段别名 → 规范字段
    let normalized = arr.into_iter().map(normalize_parallel_task).collect();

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
/// 参考 Fork Subagents 设计：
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
    /// 子代理的最大执行时长（秒），Inline / Fork 共用
    ///
    /// 与 `max_iterations` 解耦：`max_iterations` 控制推理循环次数，
    /// `timeout_secs` 控制总执行时间。0 表示使用默认值：Inline 3900s
    /// （略大于批墙钟 3600s，让批次墙钟先生效）、Fork 3600s。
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
    /// 结构化输出契约（JSON Schema，可选）
    ///
    /// 声明后：子代理工具集额外注入 `structured_output` 工具，提示词追加
    /// 「完成前必须调用它」的指令；子代理调用后按此 schema 校验参数，
    /// 校验通过即结束并以 JSON 作为结论返回（`SubagentResult::structured`）。
    /// 未声明时保持纯文本行为，不注入任何额外工具或提示字节。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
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
            output_schema: None,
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
    /// 声明的结构化输出（子代理调用 `structured_output` 且通过 schema 校验时回填）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<serde_json::Value>,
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
    /// 中断路径（如单次推理超时）的失败原因。
    ///
    /// `Some` 表示这次运行**没有正常收尾**：`output` 为空，但前面的迭代
    /// 确实已经花了 token、也确实落盘过文件。走 Err 返回的话这些账本会随
    /// `CoreError` 一起蒸发，`execute` 只能填 0，父代理于是看到
    /// 「✅ 0 成功 … 迭代 0 轮 / Token 0」——明明跑了 5 轮却被判定为
    /// 「什么都没干」，只能整批重做（2026-11-06 15:00 会话实证）。
    /// 因此中断也要把真实账本带回来，失败原因改用这个字段传递。
    abort_reason: Option<String>,
    /// 结构化的最终结论（声明了 `output_schema` 且校验通过时）
    structured: Option<serde_json::Value>,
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
    inboxes: Arc<std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<String>>>>,
    inbox_receivers:
        Arc<std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedReceiver<String>>>>,
    id: String,
}

impl ActiveAgentGuard {
    /// 注册一条 Running 记录并返回守卫；守卫 drop 时记录必被移除。
    async fn register(
        active_agents: Arc<RwLock<Vec<ActiveSubagent>>>,
        inboxes: Arc<std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<String>>>>,
        inbox_receivers: Arc<
            std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedReceiver<String>>>,
        >,
        agent: ActiveSubagent,
    ) -> Self {
        let id = agent.id.clone();
        {
            let mut agents = active_agents.write().await;
            agents.push(agent);
        }
        Self {
            active_agents,
            inboxes,
            inbox_receivers,
            id,
        }
    }
}

impl Drop for ActiveAgentGuard {
    fn drop(&mut self) {
        // Drop 是同步的，不能 .await tokio RwLock。所有写临界区都是毫秒级短操作，
        // try_write 正常必中；竞态失败时降级为后台任务回收；连 runtime 都没有的
        // 极端场景由 execute_parallel_inner 末尾的批次僵尸清理兜底。
        let id = self.id.clone();
        // 收件箱是同步 std::sync::Mutex，随手清掉；receiver 可能已被循环取走，
        // 这里 remove 是幂等的。
        if let Ok(mut map) = self.inboxes.lock() {
            map.remove(&id);
        }
        if let Ok(mut map) = self.inbox_receivers.lock() {
            map.remove(&id);
        }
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
    /// 父→子消息发送端（key=子代理 id）。仅 Inline 模式注册；
    /// 进程隔离的 Fork 模式没有活通道，`send_message` 会明确报不支持。
    inboxes: Arc<std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<String>>>>,
    /// 子代理循环启动时取走的收件端（取走后 map 里只剩发送端）。
    inbox_receivers:
        Arc<std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedReceiver<String>>>>,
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
    /// 父会话缓存路由键（OpenAI `prompt_cache_key` / Anthropic `metadata.user_id`）。
    /// 子代理推理请求携带此键，使同一会话内的父子请求落到同一网关缓存区，
    /// 避免子代理每轮冷启动。`None` 时不发送（兼容旧构造路径）。
    prompt_cache_key: std::sync::RwLock<Option<String>>,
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
        ["edit_file", "edit_file", "run_command", "todo_write"]
            .iter()
            .map(|s| s.to_string()),
    );
    tools
}

mod impl_control;
pub use impl_control::AgentWaitOutcome;
mod impl_core;
mod impl_execute;
mod impl_loop;
mod impl_permission;
mod impl_prompt;
mod impl_select;
mod impl_status;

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
        "从共享黑板读取其他子代理的发现。参数: key - 要读取的键，不填返回全部条目。",
        ToolCategory::System,
        RiskLevel::Low,
    )
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "key": {
                "type": "string",
                "description": "要读取的键（可选，不填返回全部）"
            }
        }
    }))
    .with_parallelizable(true)
}

/// 子代理结构化输出工具名（仅在声明 `output_schema` 时注入）。
pub const STRUCTURED_OUTPUT_TOOL_NAME: &str = "structured_output";

/// 创建结构化输出工具定义
///
/// 参数 schema 直接用调用方声明的 `output_schema`：模型提交的 JSON 对象
/// 就是最终结论本体，框架按同一 schema 校验，不再二次包裹一层字段。
fn create_structured_output_tool(schema: serde_json::Value) -> Tool {
    Tool::new(
        STRUCTURED_OUTPUT_TOOL_NAME,
        "提交本次任务的结构化最终结论。参数必须是符合调用方 output_schema 的 JSON 对象；\
         校验通过后任务立即结束，校验失败会返回具体错误供修正后重提。",
        ToolCategory::System,
        RiskLevel::Low,
    )
    .with_parameters(schema)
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
mod tests;
