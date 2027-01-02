// =============================================================================
// SinoCode Core - Agent Loop 状态机
// =============================================================================
// Agent Loop 是 SinoCode 的核心执行引擎，采用有限状态机（FSM）设计。
//
// 设计理念：
//   六层架构和 Harness 工程，SinoCode 的
//   Agent Loop 将 Agent 的执行过程建模为明确的状态转换，而非简单的
//   "推理-回答"循环。每个状态有明确的职责、前置条件和后续状态。
//
// 状态机图：
//                    ┌─────────────────────────────────┐
//                    │                                 │
//                    ▼                                 │
//   IDLE ──► BUILDING_PROMPT ──► INFERRING ──► DECIDING
//               ▲                     │              │
//               │                     │              ├──► RESPONDING ──► IDLE
//               │                     │              │
//               └─── EXECUTING ◄──────┘              └──► WAITING_APPROVAL
//                      │                                      │
//                      └──► COMPACTING ──► BUILDING_PROMPT    │
//                                                             ▼
//                    ERROR ◄── (任何状态)              EXECUTING / IDLE
//
// 状态说明：
//   IDLE             - 空闲，等待用户输入
//   BUILDING_PROMPT  - 构建推理提示词
//   INFERRING        - 模型推理中
//   DECIDING         - 解析模型输出，决定下一步动作
//   EXECUTING        - 执行工具调用
//   RESPONDING       - 返回结果给用户
//   WAITING_APPROVAL - 等待用户审批高风险操作
//   COMPACTING       - 压缩上下文
//   ERROR            - 错误处理
// =============================================================================

use crate::agent_mode::AgentMode;
use crate::checkpoint::CheckpointManager;
use crate::circuit_breaker::{CircuitBreaker, CircuitBreakerConfig};
use crate::config::OutputStyle;
use crate::context::{ContextManager, TokenBudget};
use crate::convert::{mcp_tool_to_definition, tool_to_definition};
use crate::error::{CoreError, CoreResult};
use crate::goal_evaluator::{EvaluationEvidence, GoalEvaluator};
use crate::memory::MemoryManager;
use crate::prompt_cache::PromptCache;
use crate::subagent::SubagentManager;
use crate::task_tree::TaskNode;
use crate::token_counter::TokenCounter;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sinocode_models::effort::EffortLevel as AgentEffortLevel;
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatStreamChunk, EffortLevel, ExtendedThinkingConfig, FunctionCall,
    MessageContent, ToolCall, ToolDefinition,
};
use sinocode_plugins::hooks::{HookContext, HookEvent, HookManager};
use sinocode_sandbox::error::SandboxError;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_sandbox::permission::{
    OperationRequest, OperationType, RiskLevel as SandboxRiskLevel,
};

// 沙箱预检结论类型：hooks_sandbox 是私有模块，经此处再导出给宿主（TUI 审批门
// match 它的变体）；实现见 `hooks_sandbox::check_sandbox_for_tool`。
pub use hooks_sandbox::SandboxVerdict;
// P3：证据日志的**只读**观测门面。security_gate 是私有模块（判定链细节不该
// 外泄），但「最近命中了哪些规则」是宿主（GUI 仪表盘 / CLI）需要的可观测性，
// 因此只再导出查询函数与摘要结构。
pub use security_gate::{observe_journal, JournalEntry, JournalSummary};
use sinocode_tools::error::ToolError;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp::McpClient;
use sinocode_tools::partition::infer_dependencies;
use sinocode_tools::types::{PermissionPolicy, RiskLevel, ToolExecutionResult, ToolImage};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, trace, warn};

// =============================================================================
// JSON 修复辅助函数
// =============================================================================

/// 尝试修复「模型笔误」型的 JSON 字符串；**不修复被截断的参数**。
///
/// 对标 Pi `parseToolCallArguments`（`packages/ai/src/utils/json-parse.ts:106`）：
/// 一次工具调用**结束后**，参数文本必须原样是完整合法的 JSON；靠补后缀、
/// 截前缀救出来的「合法」JSON 往往语义不完整（content 被截短 / 缺
/// new_str），拿去执行会静默写坏文件或抛缺参错误，模型随后反复原样重试。
///
/// 会话实证 session_202611042048359350000：旧实现把
/// `{"file_path":"...", "content":"<长文>"` 逐步回退 + 补括号，救成
/// `{"file_path":"..."}` 或 content 被截短的合法对象，导致 write_file
/// 连续 47 次报 `"content" is a required property`、任务卡死。
///
/// 因此这里只保留两类**不丢数据**的修复：
/// 1. 原样合法 JSON → 直接返回；
/// 2. `"key"::` 双冒号笔误 → 折叠为 `"key":`（纯 ASCII、整体重解析成功才返回）。
///
/// 对于「截断/不完整」的 JSON 一律返回 `None`，由各调用点（主循环串行/并发
/// 分支、子代理、TUI）把「参数在流式传输中被截断、未执行」作为工具结果回给
/// 模型，配合 `collect_stream` 收尾处的整批失败化打断重试死循环。
pub fn try_fix_truncated_json(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 原样合法 JSON：直接放行（不改动任何字节）。
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return Some(trimmed.to_string());
    }

    // 双冒号笔误修复：模型偶发把 "key": 写成 "key"::（v1.0.506 会话实测，
    // deepseek 流式输出 read_file 参数时出现 "estimate"::）。只折叠紧跟在
    // 引号后的 `::`——字符串值内部的 ::（如 "a::b"）前面不是引号，不受影响；
    // 合法 JSON 在上方已提前返回，这里折叠后必须整体重解析成功才返回。
    // 纯 ASCII 替换，无字符边界问题。
    if trimmed.contains("\"::") {
        let collapsed = trimmed.replace("\"::", "\":");
        if serde_json::from_str::<serde_json::Value>(&collapsed).is_ok() {
            return Some(collapsed);
        }
    }

    // 截断/不完整的 JSON 不再 salvage：返回 None，让调用方 fail-fast。
    None
}

/// 判断一条消息是否为引擎注入的 user 消息（不是用户真实输入）。
///
/// 供前端展示层过滤：注入消息不渲染成用户气泡、不计入展示下标。否则
/// MessagesSynced / 会话恢复把带注入消息的权威历史换入展示装配后，工具卡片
/// 的 `msg_index` 会整体漂移——历史区成片显示「工具调用准备中…」
/// （实测 2026-11-16：任务完成后向前翻聊天记录即此症状）。
///
/// 判定按新旧双轨：新数据带 [`ChatMessage::INJECTED_MARKER`] 标记
/// （[`ChatMessage::user_injected`] 写入，随会话持久化）；旧会话存量消息
/// 没有标记，退回按已知注入文本前缀识别（与 [`AgentLoop::is_agent_hint`] 同源）。
pub fn is_agent_injected_user_message(m: &sinocode_models::types::ChatMessage) -> bool {
    m.is_user_injected()
        || m.is_compaction_notice()
        || (m.role == "user" && AgentLoop::is_agent_hint(&m.content.as_text()))
}

/// 工具参数在流式传输中被截断/损坏、且无法安全修复时，回给模型的统一提示。
///
/// 与 Pi `argumentsError` 同口径：明确告诉模型「是数据没传完，不是你漏传参数」，
/// 并要求拆小重发，避免它把半截参数原样重发形成重试死循环
/// （session_202611042048359350000 中 write_file 连续 47 次即此症状）。
pub fn truncated_tool_arguments_message(tool_name: &str, parse_err: &str) -> String {
    format!(
        "工具 {tool_name} 的参数在流式传输中途被截断/损坏，未执行（解析错误: {parse_err}）。\
这不是你漏传了某个参数，而是参数 JSON 没传完整。请勿原样重发同一组参数；\
请重新发起：① 单次只调用 1 个工具、把 content/new_str 等长文本拆到最小；\
② 写大段内容先写文件头部，再用 edit_file 分多次追加，避免整篇文档塞进一次调用；\
③ 缩短内容、确保参数 JSON 完整闭合后再提交。"
    )
}

/// 工具失败事件的 `error_message` 统一截断口径：超过 `max_chars`（按字符计，
/// 多字节中文安全）时截断并追加「…(已截断)」标记。
///
/// 【会话实证】session_202610271017554360000（2026-10-27）：search_files
/// 幻觉路径的全量教学报错共 391 字节，200 字符硬截断点恰好落在锚点路径
/// `'D:\develop\sinocode\crates'` 中间，前端工具卡片与会话落盘显示成
/// 「…请先用 list_directory 查看最近的存在目录 'D:\develop\sinocode\」——
/// 引号未闭合、路径半截，被用户误读为「锚点路径本身算错了/写死了盘符」。
/// 实际模型收到的是全文（锚点正确且自带相似路径建议）。教训：截断必须留痕，
/// 且不能把 `\` 留在末尾制造"路径仍在延续"的假象。
///
/// 注意：模型侧（`ChatMessage::tool_result`）始终收到**全文**；本截断只影响
/// `ToolCallFinished` 事件（GUI 卡片 / 会话事件落盘的展示字段）。
pub(crate) fn truncate_error_message(msg: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "…(已截断)";
    if msg.chars().count() <= max_chars {
        return msg.to_string();
    }
    let mut out: String = msg
        .chars()
        .take(max_chars.saturating_sub(SUFFIX.chars().count()))
        .collect();
    // 反斜杠收尾会让人误以为路径/转义序列仍在延续（本次事故的直接诱因）
    while out.ends_with('\\') {
        out.pop();
    }
    out.push_str(SUFFIX);
    out
}

// =============================================================================
// Agent 状态定义
// =============================================================================

/// Agent Loop 的九种状态
///
/// 每个状态代表 Agent 执行周期中的一个阶段。
/// 状态转换由 `AgentLoop` 的 `transition` 方法管理，
/// 确保只允许合法的状态转换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentState {
    /// 空闲状态：Agent 刚启动或刚完成一个任务周期，等待用户输入
    Idle,

    /// Prompt 构建状态：正在组装即将发送给模型的上下文
    BuildingPrompt,

    /// 推理状态：模型正在处理 Prompt 并生成响应
    Inferring,

    /// 决策状态：解析模型输出，判断是工具调用还是直接回复
    Deciding,

    /// 执行状态：正在执行模型请求的工具调用
    Executing,

    /// 响应状态：将模型输出呈现给用户
    Responding,

    /// 等待审批状态：高风险操作需要用户确认
    WaitingApproval,

    /// 压缩状态：上下文 Token 超限，正在压缩对话历史
    Compacting,

    /// 错误状态：发生了需要处理的异常
    Error,
}

/// 步骤分类结果（对标 MiMo-Code 的 StepClassification）
///
/// 根据 finish_reason、内容、工具调用状态判断下一步行为。
/// 解决 sinocode 的核心问题：think-only/empty/filtered 响应被误判为最终回复。
#[derive(Debug, Clone, PartialEq, Eq)]
enum StepClassification {
    /// 正常完成：有文本内容，finish_reason=stop
    Final,
    /// 继续循环：有工具调用需要执行
    Continue,
    /// 文本工具调用：模型用文字描述工具而非使用 API
    TextToolCall,
    /// 仅思考：只有推理内容，无文本/工具
    ThinkOnly,
    /// 无效/空响应：无任何内容
    Invalid,
    /// 内容被过滤：finish_reason=content_filter
    Filtered,
    /// 模型错误：finish_reason=error
    Failed(String),
}

/// 文本包裹工具调用恢复结果
struct ToolCallRecovery {
    /// 恢复的工具调用
    calls: Vec<ToolCall>,
    /// 移除工具调用后的清理文本
    cleaned_text: String,
}

/// G16: 防休眠守卫的 RAII 包装
///
/// 在自主循环任务期间防止系统休眠。
/// 仅在 `should_start=true` 且 `power_inhibit::start` 成功时持有守卫，
/// Drop 时自动调用 `power_inhibit::stop` 释放 inhibit 锁。
struct PowerInhibitGuard {
    /// 是否由本 guard 启动了防休眠（用于决定 Drop 时是否 stop）
    active: bool,
}

impl PowerInhibitGuard {
    /// 条件性启动防休眠守卫
    ///
    /// # 参数
    /// - `should_start`: 是否应该启动（如 max_iterations > 1）
    /// - `reason`: 防休眠原因
    fn maybe_start(should_start: bool, reason: String) -> Self {
        if !should_start {
            return Self { active: false };
        }
        let started = crate::power_inhibit::start(reason);
        Self { active: started }
    }
}

impl Drop for PowerInhibitGuard {
    fn drop(&mut self) {
        if self.active {
            crate::power_inhibit::stop();
        }
    }
}

/// Goal Gate 判定结果（对标 MiMo-Code 的 goalGate verdict）
///
/// Goal Gate 机制（packages/opencode/src/session/goal.ts）
/// 但使用轻量级启发式规则而非独立 judge 模型评审。
///
/// 在 StepClassification::Final 时触发，检查模型声称的"任务完成"
/// 是否真正满足用户请求。如果判定未完成，注入合成 user message
/// 强制模型继续工作。
#[derive(Debug, Clone, PartialEq, Eq)]
enum GoalGateVerdict {
    /// 任务已完成，允许 Agent 停止
    Completed,
    /// 任务未完成，需要继续工作（附带注入的提示）
    NeedsMoreWork(String),
    /// 模型表示无法完成（遇到无法解决的障碍），
    /// 允许停止但提示用户
    Impossible(String),
}

/// Goal Gate 最大反应次数（对标 MiMo-Code 的 MAX_GOAL_REACT=12）
///
/// 超过此限制后允许停止，避免 Goal Gate 导致无限循环。
const MAX_GOAL_REACT: u32 = 12;

/// Task Gate 最大反应次数（对标 MiMo-Code 的 MAX_TASK_GATE_MAIN_REACT=3）
///
/// Task Gate 基于 task_tree 状态（无判官模型），无法区分"模型仍在工作"
/// 和"模型在拖延"，因此保守设为 3。超过此限制后允许停止。
const MAX_TASK_GATE_REACT: u32 = 3;

/// 任务级重试最大次数（对标 MiMo-Code 的三层 Retry 机制 Layer 2）
///
/// 当步骤级重试耗尽或推理失败时，允许整个任务重试的次数。
/// 超过此限制后，真正终止任务并进入 Error 状态。
const MAX_TASK_RETRY: u32 = 3;

/// 任务级重试的最大退避上限（秒），防止指数退避过大
const MAX_TASK_BACKOFF_SECS: u64 = 30;

/// Text Loop / N-gram 最大恢复次数（对标 MiMo-Code 的 TEXT_LOOP_MAX_RECOVERY=2 和 TEXT_NGRAM_MAX_RECOVERY=2）
///
/// 当检测到文本循环或 N-gram 异常重复时，首次注入温和提示（MILD/REMIND），
/// 第二次注入强烈提示（STRONG/REPLAN），超过此限制后终止任务。
/// sinocode 将 Text Loop 和 N-gram 检测合并为统一的恢复流程。
/// 空链接刷屏（empty_link）共用此预算；JS 泄漏（js_leak）自 v1.0.384 起使用
/// 独立预算 [`JS_LEAK_MAX_RECOVERY`]，避免两类互不相关的检测互相耗尽配额误杀任务。
const TEXT_NGRAM_MAX_RECOVERY: u32 = 2;

/// JS 泄漏/占位符退化的定向恢复最大次数（v1.0.384 起独立计数）
///
/// v1.0.384 之前 js_leak 与 ngram/空链接共用 `text_ngram_recovery_count`，
/// 实测合法 bug 报告被误判 3 次即耗尽共享预算并终止了已基本完成的任务
/// （session_202609240709345400000）。独立预算后只统计真正的 JS 泄漏恢复。
const JS_LEAK_MAX_RECOVERY: u32 = 2;

/// 输出异常（模型自造 system-reminder / 回显系统提示词）定向恢复最大次数
/// （v1.0.388 起独立计数，与 ngram/js_leak 预算分开，避免互不相关的检测互相耗尽配额）
const OUTPUT_ANOMALY_MAX_RECOVERY: u32 = 2;

/// 空链接引用刷屏退化阈值（v1.0.130 修复根因）
///
/// mimo 等模型退化时会把工具调用轨迹式语法 `[](...)` 逐条复读成数百行
/// （如 `[](pattern:class TeacherController)`），每行内容不同，N-gram 重复检测
/// 无法捕获。这里统计 `[](` 空链接出现次数，超过阈值判定为退化刷屏。
/// 正常正文中 `[](` 空链接出现 1~2 次属模型习惯，8 次以上基本可判定为退化。
const EMPTY_LINK_SPAM_THRESHOLD: usize = 8;

/// JS 内省泄漏强信号阈值（v1.0.136 / v1.0.384）
///
/// 强信号：代码围栏（```）与行内反引号代码段【之外】出现未插值模板占位符
/// `${...}` 或 `[object Object]`。这类 token 几乎不可能出现在正常分析 prose 中，
/// 出现 1 处即判定退化，触发定向恢复重新生成。
const JS_LEAK_STRONG_THRESHOLD: usize = 1;

/// JS 内省泄漏弱信号阈值（v1.0.384 修订，原值 1）
///
/// 弱信号：代码外 prose 中独立成词的 `undefined`/`NaN`。v1.0.136 阈值为 1，
/// 但实测（session_202609240709345400000，2026-09-24）模型输出的**合法 bug
/// 分析报告**会自然讨论 undefined/NaN，例如「解构 pets 为 undefined 导致游戏
/// 模块全挂」「amount/exp 直接拼进 SQL，非 number 时 SQL 注入或负数/NaN」，
/// 阈值 1 导致 3 份正常报告被误判，叠加共享恢复预算后任务被错误终止。
/// 弱信号需累计 ≥3 处才判退化（模型拼接值泄漏通常成片出现）；零星弱信号由
/// `strip_js_leak_refs` 在内容落盘前静默剥离，不触发生成/终止。
const JS_LEAK_WEAK_THRESHOLD: usize = 3;

/// 任务总结输出规范（供空响应续写、最大迭代收尾等强制总结场景复用）
///
/// 对标主流 AI 编程助手（如 TraeCN）的任务总结结构，明确要求按固定分区输出：
/// 完成的工作（逐项对照用户原始请求作答）、修改/新增的文件、测试验证、
/// 遇到的问题、下一步建议与结论。2026-11-20 完善：总结必须回答用户提出的
/// 每个问题（不得只报工作量），必要时给下一步建议，终端宿主保持精简。
/// 同时强调与上文保持一致但不重复堆砌，避免出现「重复提示 + 重复结论」。
const TASK_SUMMARY_INSTRUCTION: &str = "\
请立即输出规范 Markdown 总结：单独一行 `<summary-start>` 开头，正文以 `## 任务完成` 作标题，按分区列出（无内容的分区省略）：\n\
- **完成的工作**：逐项对照用户原始请求，一行一项；用户提出的每个问题/子项都要给出答案或结论，不得只报工作量\n\
- **修改/新增的文件**：路径及改动要点\n\
- **测试与验证**：已验证的内容\n\
- **遇到的问题与解决**：无则省略\n\
- **下一步建议**：有遗留、风险或自然的后续动作时给 1-3 条具体可行的建议；全部完成且无后续则省略\n\
- **结论**：一句话最终状态\n\
最后单独一行 `</summary-end>`。\n\
**只输出这一份总结**：细节全部放进分区，块外不再写另一篇总结；与上文一致但不重复堆砌；保持精简（短句列表，不复述过程流水账）；结束语另起空行成段，不贴在最后一个列表项后。";

/// E2: 连续工具调用失败次数上限（Mistake Limits）
///
/// 对标 Cline v3.76 的 mistake limits。工具执行失败（success=false 或 Err）
/// 时递增 consecutive_tool_failures，成功时归零。超过此上限自动终止推理循环，
/// 避免模型反复尝试同一失败操作浪费 token。设为 5 次给予模型合理的试错空间。
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 5;

/// 同一「工具 + 参数 + 报错」的原样重发，第几次起提醒、第几次起硬停。
///
/// 背景（session_202611042048359350000，2026-11-04 21:02–22:25）：`write_file` 的
/// `content` 在流式传输中丢失后，模型连续 **49 次**原样重发同一个
/// `{"file_path": "..."}`，每次都以 `参数验证失败: "content" is a required property`
/// 收场。参数错误按分类属于 `is_recoverable()`，**不计入**
/// `consecutive_tool_failures`，5 次 Mistake Limits 对这种循环形同虚设；而按归一化
/// 目标计数的 `consecutive_failed_key` 又被穿插的 read_file 成功反复归零，连换策略
/// 提示都是 0 次触发 —— 两道防线都以「穿插的成功」为盲区。
///
/// 因此单列一条只认「逐字相同的失败」的计数，且**不看穿插的成功**：
/// - 第 2 次：注入一次提醒（第一次留给模型看到报错后自行改正）；
/// - 第 5 次：与 Mistake Limits 同额预算，终止本轮循环。
const IDENTICAL_FAILURE_HINT_AT: u32 = 2;
pub(crate) const IDENTICAL_FAILURE_HARD_STOP: u32 = 5;

/// 上下文超限自动压缩重试次数上限（MAX_CONTEXT_LIMIT_RETRIES）
///
/// 当 provider 返回上下文超限错误时，自动触发压缩并重试推理。
/// 超过此上限后放弃重试，转为 Error 状态。
const MAX_CONTEXT_LIMIT_RETRIES: u32 = 5;

/// 工具阶段外层硬中止上限（秒）：单个 `run_command` 上限 8h + 10 分钟收尾余量。
///
/// 该值同时被主循环的工具阶段竞态与子代理批墙钟的编译期护栏引用：
/// 批墙钟（`SUBAGENT_BATCH_WALL_SECS`）必须显著小于它，才能保证批次墙钟先生效、
/// 已完成 worker 的结果不被外层硬闸整批丢弃。
pub(crate) const TOOL_PHASE_WALL_SECS: u64 = 8 * 3600 + 600;

impl fmt::Display for AgentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            AgentState::Idle => "空闲",
            AgentState::BuildingPrompt => "构建Prompt",
            AgentState::Inferring => "推理中",
            AgentState::Deciding => "决策中",
            AgentState::Executing => "执行中",
            AgentState::Responding => "响应中",
            AgentState::WaitingApproval => "等待审批",
            AgentState::Compacting => "压缩中",
            AgentState::Error => "错误",
        };
        write!(f, "{}", name)
    }
}

/// 判断给定状态是否为终止状态（不再需要继续处理）
impl AgentState {
    /// 是否为终止状态
    pub fn is_terminal(&self) -> bool {
        matches!(self, AgentState::Idle | AgentState::Error)
    }

    /// 是否为活跃状态（Agent 正在工作中）
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            AgentState::BuildingPrompt
                | AgentState::Inferring
                | AgentState::Deciding
                | AgentState::Executing
                | AgentState::Compacting
        )
    }

    /// 是否允许用户中断
    pub fn is_interruptible(&self) -> bool {
        matches!(
            self,
            AgentState::Inferring | AgentState::Executing | AgentState::WaitingApproval
        )
    }
}

// =============================================================================
// 工具错误分类
// =============================================================================

/// 工具执行错误的精细化分类
///
/// 用于根据错误类型提供针对性的恢复提示和策略调整建议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolErrorClass {
    /// 瞬时错误（可重试）
    Transient,
    /// 持久错误（不可重试）
    Persistent,
    /// 未知错误
    Unknown,
    /// 文件不存在
    FileNotFound,
    /// 权限不足
    PermissionDenied,
    /// 参数无效
    InvalidArguments,
    /// 内容锚点不一致（R47）：编辑类工具待替换的 old_content/hash/行锚点
    /// 与磁盘当前内容不一致（未找到 / 匹配不唯一 / 部分操作失败）。根因通常是
    /// 读取内容过时或模型凭记忆编造上下文，恢复方式是重新读取最新内容而非改 new_string。
    EditConflict,
    /// 网络错误
    NetworkError,
    /// 速率限制
    RateLimited,
    /// 超时
    Timeout,
    /// 工具不存在
    ToolNotFound,
}

impl ToolErrorClass {
    /// 根据错误消息推断错误分类
    ///
    /// 注意：此方法基于错误消息字符串匹配，必须与 `ToolError` 的 Display 实现
    /// （`sinocode-tools/src/error.rs`）保持同步。关键 Display 格式：
    /// - `ToolNotFound` → "工具未注册: {0}"
    /// - `InvalidArguments` → "工具参数错误 [{tool}]: {message}"
    /// - `TimeoutError` → "工具执行超时: {0}"
    /// - `PermissionDenied` → "工具权限不足: {0}"
    /// - `ExecutionFailed` → "工具执行失败 [{tool}]: {message}"
    pub fn from_error_message(msg: &str) -> Self {
        let lower = msg.to_lowercase();

        // 危险命令硬拒（tools 层 dangerous_command_reason 的固定前缀）：
        // 必须最先判定。理由虽只回显首行，但命令文本里仍可能含「超时/参数」
        // 等字样，落到后面的子串扫描会误推 Timeout/InvalidArguments，给出
        // 「操作超时，请增加超时时间」这类完全错误的建议（2026-12-10 22:36
        // 会话实证：heredoc 写文档被硬拒后模型收到超时建议，反复重试）。
        if lower.contains("危险命令被阻止") {
            return Self::PermissionDenied;
        }

        // 内联 verify 失败：主命令成功但期望值没对上，属于确定性的验证失败。
        // 旧版归为 Unknown → "建议: 未知错误，请检查错误信息"，而错误文本里
        // 其实已经带了 verify 输出，等于把证据浪费掉（2026-11-30 会话实证）。
        if lower.contains("内联验证失败") || lower.contains("verify 输出") {
            return Self::Persistent;
        }

        // 工具不存在（需在 FileNotFound 之前检查，因为 "tool not found" 包含 "not found"）
        // 匹配 ToolError::ToolNotFound 的 Display "工具未注册: {0}"
        if lower.contains("tool not found")
            || lower.contains("unknown tool")
            || lower.contains("工具不存在")
            || lower.contains("工具未找到")
            || lower.contains("工具未注册")
        {
            return Self::ToolNotFound;
        }

        // 参数无效
        // 匹配 ToolError::InvalidArguments 的 Display "工具参数错误 [{tool}]: {message}"
        if lower.contains("invalid argument")
            || lower.contains("参数无效")
            || lower.contains("missing required")
            || lower.contains("缺少必要参数")
            || lower.contains("参数验证失败")
            || lower.contains("工具参数错误")
        {
            return Self::InvalidArguments;
        }

        // 内容锚点不一致（R47）——必须在 FileNotFound 之前检查：
        // "未找到要替换的内容" 这类编辑定位失败属于可恢复的内容过期，而非文件不存在，
        // 应引导模型重新读取最新内容而不是去搜文件。识别：锚点未找到 / 匹配不唯一 /
        // 部分操作失败 / 哈希未命中 等编辑类工具才会产生的报错。
        if lower.contains("未找到要替换")
            || lower.contains("未找到对应行")
            || lower.contains("哈希未命中")
            || lower.contains("matches for target string were not")
            || lower.contains("部分操作失败")
            || lower.contains("多处匹配")
            || lower.contains("处匹配")
            // v1.0.404：edit_file 缩进无关多匹配文案为"缩进无关匹配找到 N 处，请…"/
            // "缩进无关匹配在文件中共找到 N 处…"，multi_edit 为"找到 N 处缩进/换行无关
            // 匹配"——均不含连续子串"处匹配"/"多处匹配"，旧分类器漏判落到 Unknown
            // （is_recoverable=false），模型无法自我纠正且前端错误展示升级。
            || lower.contains("缩进无关匹配")
            || lower.contains("处缩进")
            || lower.contains("不唯一")
            || lower.contains("multiple matches")
            || lower.contains("did not match any instances")
            || lower.contains("not found in the specified file")
        {
            return Self::EditConflict;
        }

        // 文件不存在（含 Windows 中文系统报错"系统找不到指定的路径/文件"，os error 3/2）
        if lower.contains("not found")
            || lower.contains("不存在")
            || lower.contains("no such file")
            || lower.contains("文件不存在")
            || lower.contains("找不到")
        {
            return Self::FileNotFound;
        }

        // 权限不足
        // 匹配 ToolError::PermissionDenied 的 Display "工具权限不足: {0}"
        if lower.contains("permission denied")
            || lower.contains("权限不足")
            || lower.contains("access denied")
            || lower.contains("forbidden")
        {
            return Self::PermissionDenied;
        }

        // 网络错误
        if lower.contains("network")
            || lower.contains("connection")
            || lower.contains("dns")
            || lower.contains("网络错误")
        {
            return Self::NetworkError;
        }

        // 速率限制
        if lower.contains("rate limit")
            || lower.contains("too many requests")
            || lower.contains("429")
            || lower.contains("速率限制")
        {
            return Self::RateLimited;
        }

        // 超时
        // 匹配 ToolError::TimeoutError 的 Display "工具执行超时: {0}"
        if lower.contains("timeout") || lower.contains("timed out") || lower.contains("超时") {
            return Self::Timeout;
        }

        // 瞬时错误
        if lower.contains("temporary")
            || lower.contains("retry")
            || lower.contains("暂时")
            || lower.contains("重试")
        {
            return Self::Transient;
        }

        // 持久错误
        if lower.contains("permanent")
            || lower.contains("invalid")
            || lower.contains("syntax error")
            || lower.contains("永久")
        {
            return Self::Persistent;
        }

        Self::Unknown
    }

    /// 是否应该重试
    pub fn should_retry(&self) -> bool {
        matches!(
            self,
            Self::Transient | Self::NetworkError | Self::RateLimited | Self::Timeout
        )
    }

    /// 获取恢复提示
    pub fn recovery_hint(&self) -> &'static str {
        match self {
            Self::FileNotFound => "文件不存在，请检查路径是否正确，或使用 search_files 搜索文件",
            Self::PermissionDenied => "权限不足，请检查文件权限或尝试使用其他路径",
            Self::InvalidArguments => "参数无效，请检查参数格式和必填字段",
            Self::EditConflict => "编辑目标与文件当前内容不一致（可能上次编辑已生效或内容已变化），请先 read_file 读取该文件最新内容，再基于最新内容重新编辑",
            Self::NetworkError => "网络错误，请检查网络连接后重试",
            Self::RateLimited => "速率限制，请稍后重试",
            Self::Timeout => "操作超时，请尝试减少操作范围或增加超时时间",
            Self::ToolNotFound => "工具不存在，请检查工具名称或使用 list_tools 查看可用工具",
            Self::Transient => "瞬时错误，建议重试",
            Self::Persistent => "持久错误，请先读取上面的原始输出定位失败原因，换一种方法并在改动后重跑验证",
            Self::Unknown => "未知错误，请检查错误信息",
        }
    }

    /// 是否需要换策略
    ///
    /// 注意：`FileNotFound` 已从 needs_strategy_change 中移除，因为它被标记为
    /// `is_recoverable()`，模型可以通过换路径自我纠正，不需要策略层面的干预。
    pub fn needs_strategy_change(&self) -> bool {
        matches!(
            self,
            Self::PermissionDenied | Self::InvalidArguments | Self::ToolNotFound | Self::Persistent
        )
    }

    /// 是否为可恢复错误（对标 MiMo-Code RecoverableError）
    ///
    /// 可恢复错误（参数无效、文件不存在、工具不存在等）可以由模型
    /// 在下一轮自我纠正，因此：
    /// - 静默反馈给模型（作为 tool_result）
    /// - 不记录断路器失败（避免误触发断路）
    /// - 不记录 failed_approaches（避免策略误导）
    ///
    /// 不可恢复错误（持久错误、未知错误、网络错误、超时）需要：
    /// - 反馈给模型
    /// - 记录断路器失败
    /// - 记录 failed_approaches
    /// - 发送用户可见的失败事件
    pub fn is_recoverable(&self) -> bool {
        matches!(
            self,
            Self::InvalidArguments
                | Self::FileNotFound
                | Self::ToolNotFound
                | Self::Transient
                | Self::EditConflict
        )
    }
}

// =============================================================================
// 代码审查维度
// =============================================================================

/// 代码审查维度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDimension {
    /// 安全性审查
    Security,
    /// 性能审查
    Performance,
    /// 可维护性审查
    Maintainability,
    /// 代码风格审查
    Style,
}

impl fmt::Display for ReviewDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            ReviewDimension::Security => "安全性",
            ReviewDimension::Performance => "性能",
            ReviewDimension::Maintainability => "可维护性",
            ReviewDimension::Style => "代码风格",
        };
        write!(f, "{}", name)
    }
}

/// 审查问题
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewIssue {
    /// 严重程度（critical / high / medium / low / info）
    pub severity: String,
    /// 文件路径
    pub file_path: Option<String>,
    /// 行号
    pub line_number: Option<u32>,
    /// 问题描述
    pub description: String,
    /// 修复建议
    pub fix_suggestion: Option<String>,
}

/// 审查结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewResult {
    /// 审查维度
    pub dimension: String,
    /// 发现的问题
    pub issues: Vec<ReviewIssue>,
    /// 总体评分 (1-10)
    pub score: u8,
    /// 建议
    pub suggestions: Vec<String>,
}

/// 复杂性问题
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplexityIssue {
    /// 复杂性类型
    pub issue_type: String,
    /// 位置
    pub location: String,
    /// 描述
    pub description: String,
}

/// 简化建议
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimplifySuggestion {
    /// 建议类型
    pub suggestion_type: String,
    /// 描述
    pub description: String,
    /// 原始代码
    pub original: Option<String>,
    /// 简化后代码
    pub simplified: Option<String>,
}

/// 简化结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimplifyResult {
    /// 目标文件
    pub file_path: String,
    /// 发现的复杂性
    pub complexities: Vec<ComplexityIssue>,
    /// 简化建议
    pub suggestions: Vec<SimplifySuggestion>,
    /// 可节省的代码行数
    pub lines_savable: u32,
}

// =============================================================================
// Agent 事件定义
// =============================================================================

/// 触发状态转换的事件
///
/// 事件可以由用户输入、模型响应、工具结果或系统条件触发。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentEvent {
    /// 用户发送了新消息
    UserMessage(String),

    /// Prompt 构建完成
    PromptBuilt,

    /// 模型推理完成，返回了响应内容
    InferenceComplete,

    /// 模型返回了工具调用请求
    ToolCallRequested,

    /// 工具执行完成
    ToolExecutionComplete,

    /// 模型返回了最终回复（无需工具调用）
    FinalResponse,

    /// 用户批准了操作
    UserApproved,

    /// 用户拒绝了操作
    UserRejected,

    /// 上下文需要压缩
    CompactionNeeded,

    /// 压缩完成
    CompactionComplete,

    /// 发生了错误
    ErrorOccurred(String),

    /// 用户请求中断
    UserInterrupt,

    /// 操作超时
    Timeout,

    /// 重置 Agent 到初始状态
    Reset,
}

// =============================================================================
// Agent 输出与流式事件
// =============================================================================

/// Agent 的输出类型
///
/// 表示 Agent 在一次执行循环中可能产生的输出。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum AgentOutput {
    /// 文本回复：模型生成的最终文本回复
    Text(String),

    /// 工具调用请求：模型请求调用工具
    ToolCalls(Vec<ToolCall>),

    /// 工具执行结果：工具执行完成后的结果
    ToolResult {
        /// 工具调用 ID
        tool_call_id: String,
        /// 工具名称
        tool_name: String,
        /// 执行结果
        result: ToolExecutionResult,
    },

    /// 错误输出
    Error(String),
}

/// P0-1：PrepareRequest 钩子对本轮请求的决策
///
/// - [`PrepareRequestDecision::Proceed`]：放行，可携带本轮请求参数改写
///   （`modified_request`）与仅注入本轮的动态上下文（`additional_context`）；
/// - [`PrepareRequestDecision::Denied`]：门控拒绝本轮请求（携带原因），
///   属策略性控制流，上层据此干净终止本轮而非按故障处理。
#[derive(Debug)]
pub(crate) enum PrepareRequestDecision {
    /// 放行（无改写/注入时为默认值）
    Proceed {
        /// 本轮请求参数改写（白名单：model/temperature/max_tokens/system）
        modified_request: Option<serde_json::Value>,
        /// 仅注入本轮请求末尾的动态上下文（不写入会话历史）
        additional_context: Option<String>,
    },
    /// 门控拒绝
    Denied(String),
}

impl Default for PrepareRequestDecision {
    fn default() -> Self {
        PrepareRequestDecision::Proceed {
            modified_request: None,
            additional_context: None,
        }
    }
}

/// 单个工具的放行能力（执行器判定，界面只负责呈现）
///
/// 审批框上的每个按钮都对应一次真实的授权写入，能写入 ≠ 能解开这次拒绝：
/// 危险命令、受保护文件、沙箱越界、路径遍历、deny 规则排在授权短路**之前**，
/// 这类拒绝即使用户点了「允许」也仍会被拒。界面若不先问执行器，就只能亮出
/// 一个兑现不了的按钮（TUI §9.10 已把同一判定接进按键门控）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionGrant {
    /// 「本次 / 本会话允许」能否真的解开这次拒绝
    ///
    /// 由执行器的 `grant_can_unblock` 判定（授权短路语义试跑）。
    /// 「本项目始终允许」走的是同一条授权短路（工具名进运行时放行集），
    /// 因此同样以这一项为准。
    pub can_grant: bool,
    /// 「按路径放行」的目标路径（仅受保护文件这类拒绝才有）
    ///
    /// 由执行器的 `path_grant_target` 给出；`None` 时「按路径放行」解不开
    /// 这次拒绝，界面不应提供该选项。
    pub path_target: Option<String>,
}

/// Agent 流式事件
///
/// 在 Agent 执行过程中，通过 mpsc channel 发送给外部消费者的事件。
/// 外部消费者（如 CLI、TUI、Server）可以据此实时展示 Agent 的执行状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionSourceMsg {
    /// 消息角色（user / assistant / tool 等）
    pub role: String,
    /// 消息内容（截断后的文本，防脉冲）
    pub content: String,
}

/// 一次压缩从权威历史中移除的完整原始消息。
///
/// `CompactionSourceMsg` 是给 UI 懒加载查看的截断快照；本结构保留稳定的
/// `name` / `tool_calls` / `tool_call_id`，供 TUI 原样放进展示归档。
/// 与稳定消息 id 相同，这些字段不进入 provider 请求体——只在进程内事件里流通。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionArchivedMsg {
    pub role: String,
    pub content: MessageContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl CompactionArchivedMsg {
    pub fn from_message(message: &ChatMessage) -> Self {
        Self {
            role: message.role.clone(),
            content: message.content.clone(),
            tool_calls: message.tool_calls.clone(),
            tool_call_id: message.tool_call_id.clone(),
            name: message.name.clone(),
        }
    }

    /// 仅归档对话区会渲染的 user/assistant 消息；system 与 tool 结果不进 UI。
    pub fn from_displayable(messages: &[ChatMessage]) -> Vec<Self> {
        messages
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .map(Self::from_message)
            .collect()
    }

    /// 压缩前后两条可展示消息是否指向同一条（保留段可能被改写）。
    ///
    /// 压缩保留段不保证逐字不变：压缩收尾会裁剪长正文（保留头尾片段，开头
    /// 不变）、剥离 assistant 自产 `<summary-start>` 进度摘要块，还会把配对
    /// 不完整的工具调用清除或降级成占位文本（`normalize_compact_tail_pairing`
    /// / `enforce_context_ceiling`）。这些改写过的消息仍留在压缩后的权威历史
    /// 里，必须被认领为「保留」——否则会被重复归档，展示序列再次出现同一
    /// 条消息两份、卡片下标漂移。真正被移除的旧消息才应归档。
    pub fn display_message_related(before: &ChatMessage, after: &ChatMessage) -> bool {
        if before.role != after.role || (before.role != "user" && before.role != "assistant") {
            return false;
        }
        fn call_ids(m: &ChatMessage) -> Vec<&str> {
            m.tool_calls
                .iter()
                .flatten()
                .map(|tc| tc.id.as_str())
                .filter(|id| !id.is_empty())
                .collect()
        }
        fn canonical_text(text: &str) -> String {
            crate::context::ContextManager::strip_self_summary_blocks(text)
                .trim()
                .to_string()
        }
        fn text_related(x: &str, y: &str) -> bool {
            let cx = canonical_text(x);
            let cy = canonical_text(y);
            if cx == cy {
                return true;
            }
            if cx.is_empty() || cy.is_empty() {
                return false;
            }
            // 截断保留头部 3/4（开头不变）、剥离摘要块只去掉中段片段：两者都保持
            // 开头一致，按头部前缀比对即可，不用宽松的 contains（短文本会被长
            // 文本吞掉，误认成同一条）。
            let head = |s: &str| s.chars().take(48).collect::<String>();
            cy.starts_with(&head(&cx)) || cx.starts_with(&head(&cy))
        }
        let bt = call_ids(before);
        let at = call_ids(after);
        // 工具调用消息的身份是 call_id 集合（正文常为空、参数会被改写）。
        if !bt.is_empty() && bt == at {
            return true;
        }
        if !at.is_empty() {
            return false;
        }
        let x = before.content.as_text();
        let y = after.content.as_text();
        if text_related(&x, &y) {
            return true;
        }
        // `enforce_context_ceiling` 第 4 级：整组放不进可删区间时，assistant 的
        // tool_calls 被清空、正文改写成「降级前缀 + 正文前 200 字符」。角色不变，
        // 按前缀 + stub 关系认领。
        if before.role == "assistant" && !bt.is_empty() {
            const DOWNGRADED_PREFIX: &str = "[早期工具调用（结果消息已保留在尾部）] ";
            if let Some(stub) = y.strip_prefix(DOWNGRADED_PREFIX) {
                let expected: String = x.chars().take(200).collect();
                return stub == expected;
            }
        }
        false
    }

    /// 计算压缩前后**真正被移除**的可展示消息（user/assistant）。
    ///
    /// `before` 是压缩前权威历史快照，`after` 是压缩后保留的历史。压缩保留的是
    /// `before` 的一段**尾部**，且收尾阶段可能裁剪保留段正文（保留头尾片段）、
    /// 剥离自产总结块或降级工具调用。因此从尾部按顺序认领保留项（见
    /// [`Self::display_message_related`]），未被认领的才是被压缩掉的。若直接把
    /// 整个 `before` 快照当归档下发，保留段既留在实时历史又重复进归档，展示下标
    /// 随之漂移——工具卡片会落到收尾总结消息下面。
    pub fn removed_between(before: &[ChatMessage], after: &[ChatMessage]) -> Vec<Self> {
        fn displayable(m: &ChatMessage) -> bool {
            m.role == "user" || m.role == "assistant"
        }
        let before_displayable: Vec<&ChatMessage> =
            before.iter().filter(|m| displayable(m)).collect();
        let after_displayable: Vec<&ChatMessage> =
            after.iter().filter(|m| displayable(m)).collect();
        let mut kept = vec![false; before_displayable.len()];
        // 保留段是 before 的尾部子序列：从后往前认领，指针只左移，顺序不可乱。
        let mut cursor = before_displayable.len();
        for msg in after_displayable.iter().rev() {
            let Some(idx) = (0..cursor)
                .rev()
                .find(|&idx| Self::display_message_related(before_displayable[idx], msg))
            else {
                // 压缩后新增的可展示消息（如降级成 user 的工具结果）没有对应项，跳过。
                continue;
            };
            kept[idx] = true;
            cursor = idx;
        }
        before_displayable
            .iter()
            .enumerate()
            .filter(|(idx, _)| !kept[*idx])
            .map(|(_, msg)| Self::from_message(msg))
            .collect()
    }

    pub fn into_chat_message(self) -> ChatMessage {
        ChatMessage {
            role: self.role,
            content: self.content,
            tool_calls: self.tool_calls,
            tool_call_id: self.tool_call_id,
            name: self.name,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
            id: None,
        }
    }
}

// `Done` 变体携带完整 `AgentOutput`（约 368 B），远大于其余变体。这里刻意保留
// 值语义：事件流中 `Done` 只出现一次，Box 化省下的栈空间可忽略，却会改动 20+ 处
// 跨 crate 的模式匹配与构造（GUI / SSE / CLI / evals），属于破坏性 API 变更。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentStreamEvent {
    /// 用户消息（用于 UI 恢复）。`images` 携带用户附带的图片，供聊天 UI 展示缩略图。
    User {
        content: String,
        /// 附加图像（media_type, base64 数据）。旧会话反序列化或缺省时为空。
        #[serde(default)]
        images: Vec<(String, String)>,
        /// 用户消息创建时间（用于恢复会话时还原真实创建时间戳，避免重开后显示为打开时刻）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    },

    /// 状态变更：Agent 进入新状态
    StateChanged {
        /// 旧状态
        from: AgentState,
        /// 新状态
        to: AgentState,
    },

    /// 流式 Token：模型推理时实时输出的文本片段
    Token(String),

    /// 推理开始：模型开始推理（对标 MiMo-Code 的事件边界，便于前端区分推理阶段）
    InferenceStart {
        /// 使用的模型名称
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_name: Option<String>,
        /// 当前迭代轮次
        iteration: usize,
        /// 推理开始时间（用于仪表盘统计真实响应时间）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    },

    /// 扩展思考内容：模型在思考过程中产生的内容片段
    Thinking { content: String },

    /// 推理完成：模型返回完整响应
    InferenceComplete {
        /// 模型输出的文本内容
        content: String,
        /// 是否包含工具调用
        has_tool_calls: bool,
        /// 输入 Token 数（可能为空，取决于模型是否返回）
        prompt_tokens: Option<u32>,
        /// 输出 Token 数（可能为空，取决于模型是否返回）
        completion_tokens: Option<u32>,
        /// 命中缓存的输入 Token 数（prompt cache），用于统计节省费用
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u32>,
        /// 写入缓存的输入 Token 数（prompt cache creation）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_creation_tokens: Option<u32>,
        /// 估算费用（美元）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// 上下文使用率（0.0-1.0）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_usage_ratio: Option<f64>,
        /// 上下文窗口总容量（Token），与 context_usage_ratio 同源，用于前端展示「已用/总容量」
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_capacity: Option<usize>,
        /// 使用的模型名称
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_name: Option<String>,
        /// 推理完成时间（用于仪表盘统计真实响应时间）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    },

    /// 工具调用增量（模型流式吐出工具名/参数片段时实时透出）
    ///
    /// 引擎归一（B0）：对标 TUI 的 `AppEvent::StreamToolCallDelta`，让前端在
    /// 工具参数尚未拼接完成时就渲染「调用中」预览卡片。默认不发送（见
    /// `AgentLoopConfig.emit_tool_call_delta`），仅需要该预览能力的前端开启，
    /// 以免给 GUI/REPL/evals 等既有消费者造成高频事件噪声。
    ToolCallDelta {
        /// 流中该工具调用的序号（与 collect_stream 的 index 同源）
        index: u32,
        /// 本增量携带的调用 ID（首个 delta 才有）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// 本增量携带的工具名（首个 delta 才有）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// 本增量携带的参数片段
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments: Option<String>,
    },

    /// 工具调用开始
    ToolCallStarted {
        /// 工具调用 ID
        call_id: String,
        /// 工具名称
        tool_name: String,
        /// 工具参数
        arguments: String,
    },

    /// 工具调用结束
    ToolCallFinished {
        /// 工具调用 ID
        call_id: String,
        /// 工具名称
        tool_name: String,
        /// 是否成功
        success: bool,
        /// 执行耗时（毫秒）
        duration_ms: u64,
        /// 错误信息（失败时填，用于 session 日志诊断）
        error_message: Option<String>,
        /// 是否为可恢复错误（按 ToolErrorClass.is_recoverable 分类：参数无效/文件不存在/
        /// 工具不存在/瞬时等）。前端据此用中性样式展示并打印原因，而非红色致命警示。
        /// 带 default 兼容旧会话反序列化。
        #[serde(default)]
        recoverable: bool,
    },

    /// 工具调用的**结果正文**（引擎归一 B4）
    ///
    /// `ToolCallFinished` 只带成功/失败/耗时/错误分类，不含结果正文。
    /// TUI 的工具结果卡片需要「按 call_id 精确匹配 + 结果正文（diff 解析）」，
    /// 故在 `finalize_tool_call` 的正常成功/失败路径补一条本事件。纯增量：
    /// 既有消费者（GUI/REPL/Server）不受影响（穷尽匹配加一条 arm 即可）。
    ToolCallResult {
        /// 工具调用 ID（与 ToolCallStarted 配对）
        call_id: String,
        /// 结果正文（已过 shape_tool_result_content / 结构化合并）
        content: String,
        /// 是否成功
        success: bool,
        /// 执行耗时（毫秒）
        duration_ms: u64,
    },

    /// 工具执行完成（包含执行结果，用于前端显示工具结果卡片）
    ToolExecuted {
        /// 对应的工具调用 ID。
        ///
        /// v1.0.633：异步回填（子代理批次/后台命令完成）与 run_single 路径的
        /// 结果正文此前不带 id，前端只能按 FIFO 猜配对；占位阶段已经把
        /// `ToolCallStarted` 消费掉，真实回填时 FIFO 为空 → id 恒为空串，
        /// TUI 的「等待子代理结果」在飞清单永远清不掉（2026-12-06 会话实证：
        /// 批次 08:42 完成、09:00 收尾后界面卡在 WaitingAsync，新消息全部排队）。
        /// 旧事件源可省略，消费者回退 FIFO 配对。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        /// 工具名称
        tool_name: String,
        /// 执行结果文本
        result: String,
        /// 是否错误
        is_error: bool,
        /// 该结果是否只是**后台任务的占位说明**（v1.0.447）。
        ///
        /// 异步工具在派发时就会发一条 ToolExecuted，内容形如「已派出 N 个子代理
        /// 并行执行…结果会自动回填」。观察者（CLI）据此区分「刚派出去」与
        /// 「真的跑完了」——此前 CLI 会在派发瞬间打印「[✅ 成功] xxx 执行完成」，
        /// 与紧随其后的「已派出…」自相矛盾。
        async_pending: bool,
        /// 结构化细节（可选）：工具自报的 JSON 结构，供前端按工具类型渲染
        /// （如命令的退出码/耗时、读取图片的格式/尺寸）。**不进入模型上下文**。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },

    /// 上下文压缩
    CompactionPerformed {
        /// 压缩前消息数
        messages_before: usize,
        /// 压缩后消息数
        messages_after: usize,
        /// LLM 生成的压缩摘要（若有），用于前端独立展示压缩进度、避免"失忆"
        summary: Option<String>,
        /// 压缩时被移除的原始消息尾部快照（懒加载查看用）。
        /// 前端默认不展示，点击"查看被压缩的原始消息"时按需渲染。
        #[serde(default)]
        source: Vec<CompactionSourceMsg>,
        /// 压缩从权威历史中移除的完整原始消息，供 TUI 上滚归档。
        /// 只有 user/assistant，内容与工具字段原样保留。
        #[serde(default)]
        archived: Vec<CompactionArchivedMsg>,
        /// 是否手动触发（`/compact`）。`false` = 自动压缩（阈值/管线触发）。
        /// 旧会话事件缺该字段时按自动处理（历史上绝大多数压缩都是自动的）。
        #[serde(default)]
        manual: bool,
    },

    /// 迭代进度
    IterationProgress {
        /// 当前迭代
        current: usize,
        /// 最大迭代
        max: usize,
    },

    /// 任务步骤计划（任务进度栏的勾选式步骤列表）。
    /// 模型在任务开始/推进时声明计划步骤，前端据此渲染「已完成打勾灰色、未完成亮色」的清单。
    TaskSteps {
        /// 有序步骤描述列表
        steps: Vec<String>,
        /// 已完成步骤数（0..=steps.len()）
        current: usize,
    },

    /// 目标条件更新（create_goal / update_goal / 宿主 set/clear / Goal Judge 评估后）。
    ///
    /// GUI/TUI 的目标持续展示位数据源：TODO 清单底部的目标行（GUI）、任务弹窗
    /// 底部目标区与状态栏指示（TUI）、REPL 轮末总结的目标进度段。低频事件，
    /// **持久化**（会话恢复取最后一条），与 TaskSteps 的恢复口径一致。
    /// `condition=None` 表示目标已清除；`criteria_evaluations` 是最近一次
    /// Goal Judge 的逐条达成态（空 = 尚未评估，前端不得显示假勾选）。
    GoalUpdated {
        /// 当前注册的目标条件；None = 已清除
        condition: Option<crate::goal_evaluator::GoalCondition>,
        /// 最近一次 judge 的逐条评估（index 对应 success_criteria 下标）
        #[serde(default)]
        criteria_evaluations: Vec<crate::goal_evaluator::JudgeCriterionEval>,
    },

    /// 权威会话历史回灌（引擎归一 B0）
    ///
    /// 前端在流式过程中自行拼装的历史是**展示级**的（工具参数截断、call_id 占位、
    /// 缺 tool_result 配对），直接用于下一轮会发出非法历史。本事件把引擎侧权威
    /// `messages` 整体推回，供 TUI/Server 这类双副本前端替换；`archived` 携带
    /// 因压缩被裁掉的旧消息前缀（只用于上滚展示，不参与下一轮请求）。
    ///
    /// 默认不发送（见 `AgentLoopConfig.emit_messages_synced`）：GUI/REPL 已经用
    /// `run()` 返回值与 `install_messages_mirror()`，无需重复一份体积可观的副本。
    MessagesSynced {
        /// 本轮结束时的权威消息历史
        messages: Vec<ChatMessage>,
        /// 因上下文压缩移出模型视野、仅供界面归档的消息
        #[serde(default)]
        archived: Vec<ChatMessage>,
    },

    /// Agent 执行完成
    Done {
        /// 最终输出
        output: AgentOutput,
    },

    /// 错误
    Error(String),

    /// 警告（调试阶段在前端精简显示的重要日志）
    Warning(String),

    /// 系统消息（R-FIX-2026-10-12：斜杠系统命令的执行结果回执）
    ///
    /// 与 Warning 的区别：这是**成功/中性**的系统级反馈（如「已清空会话」
    /// 「已保存」「已撤销」），前端以灰色信息框展示，不用警告色。
    System(String),

    /// 需要用户审批（支持批量工具）
    ApprovalRequired {
        /// 需要审批的工具列表（工具名, 风险等级, 参数）
        tools: Vec<(String, String, String)>,
    },

    /// 权限请求（执行器层面的权限拒绝，需要用户选择：拒绝/加入白名单/允许）
    ///
    /// 当工具因权限规则、路径安全、受保护文件等原因被拒绝时触发，
    /// 用户可在对话框中选择允许（本次）、加入白名单（永久）或拒绝。
    PermissionRequired {
        /// 需要权限审批的工具列表（工具名, 拒绝原因, 参数）
        tools: Vec<(String, String, String)>,
        /// 与 `tools` 同序的放行能力（由执行器判定，见 [`PermissionGrant`]）
        ///
        /// 判定权在执行器：界面只负责呈现，不自己猜「这次批准能不能生效」。
        /// 长度与 `tools` 一致；老事件（无此字段）按 `tools` 逐项补默认值。
        #[serde(default)]
        grants: Vec<PermissionGrant>,
    },

    /// 计划已生成（Plan Mode）
    PlanGenerated {
        /// 计划文件路径
        plan_path: String,
        /// 计划内容
        content: String,
    },

    /// 计划已批准
    PlanApproved {
        /// 待执行步骤数
        steps: usize,
    },

    /// 计划已拒绝
    PlanRejected,

    /// 审查开始
    ReviewStarted {
        /// 审查维度
        dimension: String,
    },

    /// 审查完成
    ReviewCompleted {
        /// 审查维度
        dimension: String,
        /// 评分 (1-10)
        score: u8,
        /// 发现问题数
        issue_count: usize,
    },

    /// 自动代码审查小结（v1.0.410：auto_review 全部维度完成后的汇总）。
    ///
    /// 与 Started/Completed 的逐维度状态不同，本事件承载最终 Markdown 小结，
    /// 前端在对话流中渲染；同一份小结同时以 system 消息写入会话历史（回写），
    /// 后续轮次模型可见。
    ReviewSummary {
        /// Markdown 审查小结
        markdown: String,
    },

    /// 简化分析开始
    SimplifyStarted {
        /// 目标文件路径
        file_path: String,
    },

    /// 简化分析完成
    SimplifyCompleted {
        /// 目标文件路径
        file_path: String,
        /// 简化建议数
        suggestion_count: usize,
        /// 可节省行数
        lines_savable: u32,
    },

    /// 命令输出流式事件
    CommandOutput {
        /// 输出类型：stdout 或 stderr
        stream_type: String,
        /// 输出行内容
        line: String,
    },

    /// 流式规则触发（TTSR）
    ///
    /// 当 LLM 流式输出匹配某条流式规则时触发，
    /// 当前生成流将被中止，规则提醒注入系统提示后重试。
    RuleTriggered {
        /// 触发的规则名称
        rule_name: String,
        /// 匹配到的文本
        matched_text: String,
        /// 注入的提醒文本
        reminder: String,
        /// 这是该规则第几次触发
        trigger_count: usize,
    },

    /// 会话统计（在 Done 之前发送，包含累计 Token 和费用）
    SessionStats {
        /// 累计输入 Token 数
        total_input_tokens: u64,
        /// 累计输出 Token 数
        total_output_tokens: u64,
        /// 累计估算费用（美元）
        total_cost_usd: f64,
        /// 工具调用总次数
        tool_call_count: u64,
        /// E3: 按工具名聚合的 Token 成本统计
        per_tool_token_stats: HashMap<String, ToolTokenStat>,
        /// 迭代总次数
        iteration_count: usize,
        /// 任务耗时（毫秒）
        elapsed_duration_ms: u64,
    },

    /// 子代理并行批次的**完成**进度（v1.0.433）
    ///
    /// `run_subagents_parallel` 整批常跑数分钟，此前前端在这段时间里只有一个
    /// 「运行中...」的静态卡片，用户看不到任何进展（2026-10-05 会话实证）。
    /// 子代理每完成一个，后端经 `SubagentManager::progress_callback` 推一条本事件，
    /// 前端即可实时渲染「3/6 已完成」与每个子代理的成败，不必等全批结束。
    ///
    /// 只报进度、不报结论：模型侧仍等批末统一拿到合并结果，本事件不进上下文。
    SubagentProgress {
        /// 子代理名（如 `explore-2`）
        name: String,
        /// 截至此刻本批已完成数（含本次）
        completed: usize,
        /// 本批任务总数
        total: usize,
        /// 本个子代理是否成功
        success: bool,
        /// 一句话摘要（成功取结论首行 / 失败取错误原因），供前端直接展示
        detail: String,
    },

    /// 子代理并行批次的**步骤**进度（v1.0.433）
    ///
    /// 与 `SubagentProgress` 的区别：这条在子代理**运行期间**、每轮工具调用后上报，
    /// 回答"它现在在干什么"；前者只在子代理结束后上报一次。
    /// 前端据此显示「explore-2：正在 read_file …」这类逐轮进展。
    SubagentStep {
        /// 子代理名（如 `explore-2`）
        name: String,
        /// 截至此刻全批已完成数（供前端算整体进度）
        completed: usize,
        /// 本批任务总数
        total: usize,
        /// 该子代理当前在做的动作描述（如 `read_file xxx.rs`）
        action: String,
    },

    /// 流式心跳事件
    ///
    /// 在流式推理期间定期发送，让客户端知道连接仍然活跃（即使模型尚未输出新 token）。
    /// 防止 SSE 代理/负载均衡器因空闲超时断开连接。
    /// 前端收到后无需显示，仅用于保持连接活跃。
    StreamKeepalive {
        /// 当前时间戳（RFC3339）
        timestamp: String,
    },
}

impl AgentStreamEvent {
    /// 该事件是否值得持久化到会话文件，用于重开应用后重建「结构完整、可读」的对话。
    ///
    /// 返回 `false` 的事件都是「发生极其频繁」或「对 UI 重建无独立价值」的高频账本事件：
    /// - `StateChanged`：一个长会话可累积数十万到数百万条，且状态变更对 UI 恢复无关；
    /// - `Token`：流式文本增量，最终文本已由对应的 `InferenceComplete.content` 完整承载；
    /// - `CommandOutput`：命令逐行输出，可能非常巨大，且前端不产生任何显示项；
    /// - `RuleTriggered`：流式规则触发日志，只影响推理流程，不参与 UI 重建；
    /// - `StreamKeepalive`：心跳事件，仅用于保持连接活跃。
    ///
    /// 若将以上事件全部落盘，单个会话 JSON 会膨胀到数百 MB，导致启动 `get_session` 全量
    /// 反序列化耗时数分钟、UI 假死。剔除它们后，其余事件（用户消息、InferenceComplete 完整
    /// 正文、Thinking 推理、工具调用、任务总结、计划/审查/简化、会话统计、任务步骤等）原样
    /// 保留，体积保持在合理范围，且对话仍结构完整、可读。
    /// 该事件是否值得持久化到会话文件。
    ///
    /// `SubagentStep` 属于运行期高频账本：每子代理每轮工具调用一条，量随
    /// 「子代理数 × 迭代数」放大，纳入会白白撑大会话 JSON，故不落盘
    /// （仅服务实时展示）。
    ///
    /// v1.0.436 P1：`SubagentProgress` 改为**持久化**。它是每子代理一条的
    /// 完成汇总，量级很小（一次派 6 个 = 6 条），却承载了用户最需要的信息
    /// ——「哪几个失败、失败原因是什么」。此前与 Step 一并剔除，导致重开会话后
    /// 子代理成败明细彻底消失，用户只能看到一句笼统结论。
    pub fn should_persist(&self) -> bool {
        !matches!(
            self,
            AgentStreamEvent::StateChanged { .. }
                | AgentStreamEvent::Token(_)
                | AgentStreamEvent::CommandOutput { .. }
                | AgentStreamEvent::RuleTriggered { .. }
                | AgentStreamEvent::StreamKeepalive { .. }
                | AgentStreamEvent::SubagentStep { .. }
                // 引擎归一 B0：这两个是纯实时展示/回灌事件，不落盘。
                // ToolCallDelta 与 Token 同频；MessagesSynced 是整份历史副本，
                // 落盘会与会话自身的 messages 重复且成倍放大会话 JSON。
                | AgentStreamEvent::ToolCallDelta { .. }
                | AgentStreamEvent::MessagesSynced { .. }
                // 引擎归一 B4：工具结果正文与 ToolCallFinished 成对，卡片展示用；
                // 会话重建靠 ToolCallFinished + 持久化历史，不重复落盘正文。
                | AgentStreamEvent::ToolCallResult { .. }
        )
    }
}

/// 会话统计快照
///
/// 通过 `AgentLoop::session_stats()` 获取，或在 `AgentStreamEvent::SessionStats` 中接收。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionStats {
    /// 累计输入 Token 数
    pub total_input_tokens: u64,
    /// 累计输出 Token 数
    pub total_output_tokens: u64,
    /// 累计缓存命中读取的输入 Token 数
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    /// 累计估算费用（美元）
    pub total_cost_usd: f64,
    /// 工具调用总次数
    pub tool_call_count: u64,
    /// E3: 按工具名聚合的 Token 成本统计
    pub per_tool_token_stats: HashMap<String, ToolTokenStat>,
    /// 迭代总次数
    pub iteration_count: usize,
    /// 任务耗时（毫秒）
    pub elapsed_duration_ms: u64,
    /// 正确性门控的工具效率快照（借鉴 HF harness adapters 配方）
    ///
    /// `#[serde(default)]` 保证旧的反序列化点（RPC / 事件快照测试）不因新字段失败；
    /// `skip_serializing_if` 让未接线时字节保持不变，不影响 prompt 前缀缓存。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efficiency: Option<crate::harness_intel::EfficiencySnapshot>,
}

/// E3: 按工具名聚合的 Token 成本统计
///
/// 对标 `/tools-audit`：跟踪每个工具的调用次数
/// 输入 token（工具参数序列化后的 token 估算）、输出 token（工具返回内容的 token 估算）
/// 和截断次数，用于识别高成本工具并优化使用策略。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolTokenStat {
    /// 工具名称
    pub tool_name: String,
    /// 调用次数
    pub call_count: u64,
    /// 输入 Token 累计（工具参数 args 序列化后的 token 估算）
    pub input_tokens: u64,
    /// 输出 Token 累计（工具返回 content 的 token 估算）
    pub output_tokens: u64,
    /// 发生截断的次数（结果中包含"已截断"标记）
    pub truncated_count: u64,
}

impl ToolTokenStat {
    /// 该工具的总 token 数（输入 + 输出）
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    /// 平均每次调用的 token 数
    pub fn avg_tokens_per_call(&self) -> f64 {
        if self.call_count == 0 {
            0.0
        } else {
            self.total_tokens() as f64 / self.call_count as f64
        }
    }
}

/// 根据模型名称和 Token 数估算费用（美元）
///
/// v1.0.392：生产路径统一走 [`estimate_cost_with_cache`]（按 provider 协议计价），
/// 本无缓存包装仅保留给模型目录的单元测试。
#[cfg(test)]
pub(crate) fn estimate_cost(model: &str, input_tokens: u32, output_tokens: u32) -> Option<f64> {
    estimate_cost_with_cache(
        model,
        input_tokens,
        output_tokens,
        0,
        0,
        sinocode_models::provider::ProviderType::OpenAI,
    )
}

/// 模型价格表已收敛到 `sinocode_models::model_catalog`（静态目录）与
/// `sinocode_models::pricing`（models.dev 动态缓存），本文件不再维护副本。
///
/// 根据模型名称和 Token 数估算费用（美元），支持 cache token
///
/// 1. 支持 cache_read_input_tokens（Anthropic 协议按 input 价格 10% 计费）
/// 2. 支持 cache_creation_input_tokens（Anthropic 协议按 input 价格 125% 计费）
/// 3. 未知模型时 warn 日志记录，避免静默丢弃导致 cost_cap 配额检查失效
///
/// v1.0.392：按 provider 协议区分缓存口径，修复 OpenAI/DeepSeek 协议下缓存命中
/// token 被重复加价的问题：
/// - Anthropic：input_tokens 与 cache_read/cache_creation 并列三块，分别按
///   全价 / 10% / 125% 计价相加；
/// - 其他（OpenAI/DeepSeek 等）：prompt_tokens 已包含缓存命中部分（cached_tokens
///   是其子集，已按全价计入 input_cost），不得再加价；cache_creation 协议中不存在。
pub(crate) fn estimate_cost_with_cache(
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cache_read_tokens: u32,
    cache_creation_tokens: u32,
    provider_type: sinocode_models::provider::ProviderType,
) -> Option<f64> {
    use sinocode_models::provider::ProviderType;
    let model_lower = model.to_lowercase();
    let Some(cost) = sinocode_models::pricing::resolve_cost(&provider_type, &model_lower) else {
        static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
            std::sync::OnceLock::new();
        let warned = WARNED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        if let Ok(mut set) = warned.lock() {
            if !set.contains(&model_lower) {
                warn!(
                    "模型 {} 在静态目录与 models.dev 缓存中均无价格，费用估算返回 None（cost_cap 配额检查将对该模型失效）。",
                    model
                );
                set.insert(model_lower.clone());
            }
        }
        return None;
    };

    let input_cost = input_tokens as f64 / 1_000_000.0 * cost.input_usd_per_mtok;
    let output_cost = output_tokens as f64 / 1_000_000.0 * cost.output_usd_per_mtok;
    let cache_cost = if provider_type == ProviderType::Anthropic {
        // Anthropic：三块并列，缓存部分按折扣/加价单独计价。
        // 动态目录提供了显式缓存价时优先使用，否则按协议倍率推导。
        let cache_read_price = cost
            .cache_read_usd_per_mtok
            .unwrap_or(cost.input_usd_per_mtok * 0.1);
        let cache_write_price = cost
            .cache_write_usd_per_mtok
            .unwrap_or(cost.input_usd_per_mtok * 1.25);
        cache_read_tokens as f64 / 1_000_000.0 * cache_read_price
            + cache_creation_tokens as f64 / 1_000_000.0 * cache_write_price
    } else {
        // OpenAI/DeepSeek：缓存命中已含在 input_tokens 全价中，不重复加价
        0.0
    };

    Some(input_cost + output_cost + cache_cost)
}

/// 无 AgentLoop 归属的辅助模型调用（后台 turn digest、独立压缩流程等）
/// 将 usage 直接记入全局用量账本（source=`aux:<kind>`），保证仪表盘"今日/本月"
/// 统计不漏账。任务内的辅助调用应优先用 `AgentLoop::account_aux_usage`，
/// 可同时累加任务总结统计。usage 全为 0 时跳过。
pub(crate) fn record_aux_usage(
    kind: &str,
    model: &str,
    provider_type: sinocode_models::provider::ProviderType,
    u: &sinocode_models::types::Usage,
) {
    if u.prompt_tokens == 0
        && u.completion_tokens == 0
        && u.cache_read_input_tokens == 0
        && u.cache_creation_input_tokens == 0
    {
        return;
    }
    let input = u.billable_input_tokens(provider_type.clone());
    let cost = estimate_cost_with_cache(
        model,
        u.prompt_tokens,
        u.completion_tokens,
        u.cache_read_input_tokens,
        u.cache_creation_input_tokens,
        provider_type.clone(),
    )
    .unwrap_or(0.0);
    crate::usage_accounting::record_usage_with_cache_report(
        &format!("aux:{}", kind),
        model,
        provider_type.as_str(),
        u32::try_from(input).unwrap_or(u32::MAX),
        u.completion_tokens,
        u.cache_read_input_tokens,
        u.cache_creation_input_tokens,
        cost,
        u.cache_fields_reported,
    );
}

/// 审批决定
///
/// 外部通过此枚举向 Agent Loop 提交审批结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ApprovalDecision {
    /// 批准执行
    Approved,
    /// 批准本次及后续同类操作（不再弹出审批提示）
    ApprovedAll,
    /// v1.0.437：批准并把**指定路径模式**加入白名单。
    ///
    /// 为什么需要独立变体：既有的 `ApprovedAll` 粒度是**工具名**——
    /// 用户点「加入白名单」放行 `read_file` 后，该工具触及的所有路径都开绿灯。
    /// 但用户真正想表达的往往是「就放行这个文件/这个目录」。
    /// 本变体携带用户确认过的路径模式（`E:/proj/.env`、`E:/proj/**`），
    /// 由执行器做路径级匹配，授权范围与用户意图一致。
    ApprovedWithPath {
        /// 用户确认的路径模式（可含 `**`）
        path_pattern: String,
    },
    /// 引擎归一 B0：批准并把**这一条命令**写成 `Tool(command)` 规则落
    /// `permissions.json`（对标 TUI 审批条的 `[c]` 键）。
    ///
    /// 与 `ApprovedAll`（工具名级宽授权）区分：只放行用户当下确认的那一条命令。
    ApprovedCommand {
        /// 命令原文
        command: String,
    },
    /// 引擎归一 B0：本会话内同类操作都放行（对标 TUI 审批条的 `[a]` 键），
    /// 不写持久化规则，进程退出即失效。
    ApprovedSession,
    /// 拒绝执行
    Rejected {
        /// 拒绝原因
        reason: String,
    },
}

/// 计划步骤
///
/// 在 Plan Mode 下，Agent 不直接执行工具调用，
/// 而是将工具调用记录为计划步骤，等待用户审批后再执行。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedStep {
    /// 工具名称
    pub tool_name: String,
    /// 工具参数（JSON 字符串）
    pub args: String,
    /// 风险等级
    pub risk_level: String,
}

/// 非交互式单次执行的结果
///
/// 对标 headless 模式和 `opencode run`。
/// 包含执行的完整统计信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSingleResult {
    /// 是否成功
    pub success: bool,
    /// 最终输出消息
    pub message: String,
    /// 工具调用次数
    pub tool_call_count: u64,
    /// 使用的 Token 总数
    pub tokens_used: u64,
    /// 本次执行累计输入 token
    pub input_tokens: u64,
    /// 本次执行累计输出 token
    pub output_tokens: u64,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
}

/// 流式推理的收集结果
#[derive(Debug, Clone)]
struct InferResult {
    /// 推理文本内容
    content: String,
    /// 工具调用列表
    tool_calls: Vec<ToolCall>,
    /// Token 使用量估算
    tokens_used: u64,
    /// 跨尝试累计的真实 API usage：mid-stream 重试的每次尝试都被真实计费，
    /// 账单口径必须累加；锚点口径（`last_inference_usage`）只留最后一次尝试。
    usage: Option<sinocode_models::types::Usage>,
}

// =============================================================================
// Agent Loop 执行引擎
// =============================================================================

/// Agent Loop 配置
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentLoopConfig {
    /// 最大迭代次数（防止无限循环）
    pub max_iterations: usize,

    /// 每次推理的超时时间（秒）
    pub inference_timeout_secs: u64,

    /// 整个 Agent 运行的总超时时间（秒）
    ///
    /// 与 `inference_timeout_secs` 解耦：后者保护单次 LLM 调用，本字段保护整个
    /// agent.run() 的「静止窗口」。语义为**产出感知滚动超时**（默认 172800s = 48h；
    /// 单条命令仍受 run_command 的 8 小时上限约束）：
    /// 只要近期有正文输出或有工具在有效执行，滚动基准 `last_activity_instant`
    /// 就会被重置，持续推进的长任务不会因固定墙钟被误停；仅当整个窗口内既无
    /// 正文、也无工具活动（模型/网络真正卡死）才触发，并先自动注入一次「继续」
    /// 尝试续跑（最多一次），仍无产出才停止。
    #[serde(default = "default_agent_timeout_secs")]
    pub agent_timeout_secs: u64,

    /// 触发上下文压缩的 Token 阈值
    pub compaction_threshold: usize,

    /// 是否启用自动审批（低风险操作）
    pub auto_approve_low_risk: bool,

    /// 权限模式：strict(严格) / recommended(推荐) / relaxed(宽松) / full(全权)
    ///
    /// - strict: 大多数操作需要授权（High 及以上风险均需审批）
    /// - recommended: 敏感操作需要授权（Dangerous 需审批，等同 auto_approve_low_risk=true）
    /// - relaxed: 只有危险操作才需要授权（仅 Dangerous 需审批）
    /// - full: 除删除项目目录和修改沙箱外文件，其它均无须授权
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,

    /// 是否显示国际模型提供商（默认隐藏，国内无法直接访问）
    #[serde(default)]
    pub show_international_models: bool,

    /// 是否启用「模型自动切换」（默认开启）
    ///
    /// 模型异常（超时/无正文/认证失败/限流/连通性等）时，引擎按
    /// `try_model_recovery` 自动切到备用模型链上的下一个模型；关闭后此类
    /// 异常直接停止任务，不做任何自动切换。设置页「模型设置 → AI 自动选择
    /// 模型」右侧开关经 GUI `set_config("auto_switch_model")` 持久化到本字段。
    #[serde(default = "default_auto_switch_model")]
    pub auto_switch_model: bool,

    /// 是否启用 Plan Mode（只读探索，不修改文件）
    pub plan_mode: bool,

    /// 是否运行在桌面 GUI 宿主
    ///
    /// GUI 用 react-markdown 渲染回复（GFM 表格/任务列表、代码高亮、mermaid 图），
    /// CLI 是纯终端输出。开启后提示词会说明这些呈现能力，避免模型为终端做
    /// ASCII 排版、或明明能用表格/图却退回纯文本。
    #[serde(default)]
    pub gui_surface: bool,

    /// 输出风格
    #[serde(default)]
    pub output_style: OutputStyle,

    /// Agent 努力级别（Velocity 模式）
    /// 控制 Agent 的执行深度和成本，影响模型选择、验证深度等
    #[serde(default)]
    pub agent_effort_level: AgentEffortLevel,

    /// 推理强度显式覆盖（`reasoning_effort`）
    ///
    /// 与 `agent_effort_level`（Fast/Normal/High/Ultra 的宏观四档）不同，本字段
    /// 承载 `none|minimal|low|medium|high|xhigh|max` 的完整阶梯，供 TUI `/think`
    /// 之类「按单次会话直接指定强度」的入口使用。
    ///
    /// 设计取舍：放在 `AgentLoopConfig` 而不是只靠 `session_effort` 注册表，是因为
    /// 注册表键是 `session_id`，而会话存储初始化失败时 TUI 的 `session_id` 为
    /// `None`——此时注册表路径整条失效。字段随 config 走，「配置即状态」，不依赖
    /// 进程外的会话标识。
    ///
    /// `None` = 不覆盖，沿用 `agent_effort_level` 映射（保持旧行为与默认序列化）。
    /// `effective_reasoning_effort` 仍会做 provider/模型能力与阶梯夹取，非法值不会
    /// 被直接发往端点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_override: Option<sinocode_models::reasoning_effort::ReasoningEffort>,

    /// 已信任的工具名称列表（跳过审批）
    #[serde(default)]
    pub trusted_tools: HashSet<String>,

    /// 工具级权限策略（工具名 → 策略）
    #[serde(default)]
    pub tool_permissions: HashMap<String, PermissionPolicy>,

    /// 断路器配置（未设置时使用默认值）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_config: Option<CircuitBreakerConfig>,

    /// 是否在文件编辑后自动运行 linter（自动 lint 修复）
    ///
    /// 编辑文件后自动检测项目类型并运行对应的 linter（只检查，不自动改代码）：
    /// - Rust: cargo clippy -- -D warnings
    /// - Python: ruff check
    /// - JS/TS: npx --no-install eslint
    /// - Go: go vet ./...
    ///
    /// lint 错误会反馈给 Agent 进行自动修复。需要 formatter 自动改写代码时
    /// 应同时开启 `auto_fix_after_edit`。
    #[serde(default)]
    pub auto_lint_after_edit: bool,

    /// 是否在文件编辑后自动运行测试（自动测试修复）
    ///
    /// 编辑文件后自动检测项目类型并运行对应的测试命令：
    /// - Rust: cargo test
    /// - Python: pytest
    /// - JS/TS: npm test
    /// - Go: go test ./...
    ///
    /// 测试失败会反馈给 Agent 进行自动修复
    #[serde(default)]
    pub auto_test_after_edit: bool,

    /// 是否在任务完成后自动提交 Git 变更（自动提交）
    ///
    /// 当 Agent 完成一轮对话（进入 Responding 状态）时，自动执行：
    /// 1. `git add -A` 暂存所有变更
    /// 2. `git commit -m "<message>"` 提交
    ///
    /// 提交信息从用户原始消息生成，默认关闭以避免意外提交。
    #[serde(default)]
    pub auto_commit_after_task: bool,

    /// 是否在文件编辑后自动运行 format→lint→re-lint 修复循环
    ///
    /// 自动修复机制：
    /// 1. 编辑后先运行 formatter（rustfmt / ruff format / prettier / gofmt），
    ///    仅作用于本次编辑的文件，不会重写整个项目
    /// 2. 再运行 linter 检查剩余问题
    /// 3. 若 lint 失败，再次格式化并重新检查
    /// 4. 最多重试 2 次，避免无限循环；linter 不可用/超时则直接结束
    ///
    /// 与 auto_lint_after_edit 互补：auto_fix 主动修复格式问题，auto_lint 仅报告。
    /// 启用 auto_fix_after_edit 时，会在 auto_lint 之前运行修复循环。
    #[serde(default)]
    pub auto_fix_after_edit: bool,

    /// 扩展思考配置（控制模型的深度思考能力）
    #[serde(default)]
    pub extended_thinking: ExtendedThinkingConfig,

    /// Goal Gate 的 LLM Judge 模型名称（可选）
    ///
    /// 配置后，当 `goal_gate_check` 的启发式规则无法明确判定（返回 NeedsMoreWork）
    /// 时，会调用此模型做独立 judge 评估。None 时仅使用启发式规则。
    /// goalGate 独立 judge 模型评审机制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_judge_model: Option<String>,

    /// 收尾仲裁开关（默认开启）
    ///
    /// 启发式规则判定"可以停止"、但收尾既不是规范总结（无 `<summary-start>` /
    /// `## 任务完成`）又较长（≥800 字符）时，用 LLM judge 复核一次是否真的完成：
    /// - judge 认为未完成 → 注入原因，回到循环继续工作（每轮最多仲裁 2 次）；
    /// - judge 认为完成 / 调用失败 → 放行（与旧行为一致）。
    ///
    /// judge 优先用 `goal_judge_model`，未配置则用当前提供商默认模型。
    /// 关闭后不产生额外模型调用。2026-10-29 21:11 事故：16k 字英文推演被
    /// 启发式默认放行，会话直接 Completed，任务半途而废。
    #[serde(default = "default_goal_judge_before_stop")]
    pub goal_judge_before_stop: bool,

    /// 费用上限（美元），超过后自动停止推理循环
    ///
    /// 任务级资源配额：用户可设"花费超 $X 即停"
    /// 防止 Agent 失控导致高额 API 费用。None 表示不限制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_cap: Option<f64>,

    /// Token 总量上限（输入+输出累计），超过后自动停止推理循环
    ///
    /// 与 `compaction_threshold`（单次上下文压缩阈值）不同，
    /// 本字段是整个会话的累计 token 配额。None 表示不限制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cap: Option<u64>,

    /// 无人值守自主模式：任务完成后自动退出循环，不等待用户输入
    ///
    /// 模式和 MiMo-Code 的 unattended 模式。
    /// 启用后，当 Goal Gate 判定任务完成（Completed/Impossible）时，
    /// Agent 不再进入 Idle 等待，而是直接退出 run() 循环。
    /// 适用于 CI/CD、定时任务、批处理等无人值守场景。
    /// 安全限制（max_iterations / agent_timeout_secs / cost_cap / token_cap）仍然生效。
    #[serde(default)]
    pub autonomous_mode: bool,

    /// 流式推理的 idle 超时（秒）
    ///
    /// 控制流式响应中两个 chunk 之间的最大间隔时间。
    /// 如果在此时间内没有收到新 chunk，认为连接已断，触发重试或报错。
    /// 与 `inference_timeout_secs`（总超时）解耦：
    /// - `inference_timeout_secs` 保护单次 LLM 调用的总时长
    /// - `stream_idle_timeout_secs` 保护流式响应的活跃度
    ///
    /// 默认 180 秒，0 表示禁用 idle 超时（仅使用总超时）。
    #[serde(default = "default_stream_idle_timeout_secs")]
    pub stream_idle_timeout_secs: u64,

    /// 纯思考超时（秒）：流式推理中若仅收到 thinking 增量、
    /// 没有任何 Token/工具调用输出，超过该时长即强制中断本次推理。
    ///
    /// 防止模型陷入"无限思考"死循环（持续输出 reasoning 但从不产出
    /// 实际内容/工具调用），这类场景下 idle 超时与总超时都无法及时
    /// 兜底，导致 Agent 长时间空转、前端被 thinking 事件洪泛而冻结。
    /// 默认 600 秒（配置允许的上限），0 表示禁用（仅依赖 idle/总超时）。
    /// 中断后仅记日志、自动重试下一轮，不打扰用户；跨轮空转由上层护栏
    /// （4..12 轮递进提醒 → 第 13 轮起强制落地指令 → 连续复述到 40 轮才止损）
    /// 接管。
    #[serde(default = "default_thinking_only_timeout_secs")]
    pub thinking_only_timeout_secs: u64,

    /// 连续无正文迭代上限：run 循环中连续多少次迭代（Inferring 步骤）
    /// 未产出正文 Token（仅思考/工具调用）即判定为"工具调用循环"，
    /// 先尝试切换备用模型，无可切换模型时强制终止循环。
    ///
    /// **这是唯一允许因"没有实质产出"而自动切换模型的阈值**（用户规则
    /// 2026-12-17）：自动切换只保留两类原因——① 原模型无法提供服务
    /// （认证失败 / HTTP 429 / 连通性故障 / 模型不可用）；② 连续
    /// `max_consecutive_no_content_iterations` 次迭代无实质产出。
    /// 低产出空转、首次写操作停滞、单次推理超时、纯思考 13 轮等停滞守卫
    /// 一律只止损、不再切换模型。
    ///
    /// 旧默认 8 过于激进（思考型模型常常连续多轮"仅思考 + 换参数工具"仍在
    /// 正常推进，实测 qwen4-max 在第 8 轮被换掉），现默认 64；0 表示禁用
    /// （仅依赖墙钟/总超时）。
    #[serde(default = "default_max_consecutive_no_content_iterations")]
    pub max_consecutive_no_content_iterations: u64,

    /// 连续"低产出"迭代上限：run 循环中连续多少次迭代既未调用任何文件改动/
    /// 任务规划工具，正文又短于 `LOW_OUTPUT_CONTENT_THRESHOLD`，即判定为
    /// "只读空转"（反复读文件、反复推导却始终不落笔）并强制终止循环。
    ///
    /// 与 `max_consecutive_no_content_iterations` 互补：后者依赖"工具名+完整
    /// 参数"签名，模型只要换文件、换行范围就被判为"正常进展"并清零计数，
    /// 因此"反复读不同文件、反复得出同一结论"的高 token 空转完全不受约束
    /// （实测：72 轮迭代 / 216 次工具调用中 66 次 read_file_lines，同一文件
    /// 反复重读、同一 bug 结论在 iter 34→49→70→71 反复复述，全程无任何干预）。
    /// 本字段只认"本轮是否真的产生实质产出"，与工具参数无关。
    /// 升级节奏（用户规则 2026-12-17）：一半阈值注入收敛提示，达到阈值改为
    /// 「必须落地行动」强指令（**不终止任务**），达到 4 倍阈值才硬停。
    /// 判定口径：本轮有**新目标 / 新信息 / 新推理**任一条即算推进并归零；
    /// 纯思考只要有思考的推进就不算空转。
    /// **只止损、不切模型**（切换只留给"原模型无法提供服务"与"连续 64 次无正文迭代"）。
    /// 默认 16（v1.0.603 由 64 回调：实证 64 使本会话 26 分钟空转零干预，
    /// 详见 `heuristics::default_max_low_output_iterations` 的说明），
    /// 0 表示禁用（仅依赖其余超时/循环检测）。
    #[serde(default = "default_max_low_output_iterations")]
    pub max_low_output_iterations: u64,

    /// 跨迭代"有效产出"墙钟超时（秒）：自上次「产出正文」或「工具确实成功推进」
    /// 起，若整个 run 循环超过该时长既无正文输出、也无任何有效工具产出，
    /// 即判定为"卡死黑洞"，强制触发模型恢复（切换备用模型），无可切换模型
    /// 时直接止损终止循环。属于用户规则（2026-12-17）里"原模型无法提供服务"
    /// 的一类（卡死/连接不上），因此保留自动切换。
    ///
    /// 正常的长编译/打包/安装（前台阻塞时长会被扣除，后台任务进度会刷新基准）
    /// 以及持续推进的探索性工具调用（read_file/search_files 等）都属于有效产出，
    /// 不会触发切换；只有模型真的只思考不动手、连接卡死、或工具连续失败且
    /// 无任何进展时才会兜底。与 `max_consecutive_no_content_iterations`
    /// （依赖"相同工具/无工具"签名）互补，防止"思考→换参数工具→再思考"的
    /// 跨流循环拖到 `agent_timeout_secs` 总超时。默认 600 秒（10 分钟），
    /// 0 表示禁用（仅依赖迭代计数与总超时）。
    #[serde(default = "default_no_content_wall_clock_timeout_secs")]
    pub no_content_wall_clock_timeout_secs: u64,

    /// 「首次写操作」停滞墙钟（秒）：用户目标明确要求落盘（修改/实现/修复等）
    /// 且不是验证型任务时，自本轮开始若超过该时长仍**一次成功写操作都没有**，
    /// 升级节奏（用户规则 2026-12-17）：达到阈值注入提示，两倍阈值改为
    /// 「本轮必须落最小改动」强指令（不终止），四倍阈值才止损。
    /// **不切换模型**：只允许"原模型无法提供服务"与"连续 64 次无正文迭代"
    /// 两类原因触发自动切换。
    ///
    /// 与 `no_content_wall_clock_timeout_secs` 的区别：后者的基准会被任何成功
    /// 的只读工具刷新，因此「读文件→思考→再读文件」的空转永远不会触发它。
    /// 本字段只认 `MUTATING_TOOL_NAMES` 的成功落盘——2026-12-05 21:26 会话
    /// 40 分钟内 0 次写操作、118 次只读，既有守卫全部被只读成功与 `todo_write`
    /// 绕开。任务一旦出现首次写操作，本守卫在本次 run 内永久关闭，避免对
    /// 「改一点、再读一点」的正常节奏误报。
    ///
    /// 默认 600 秒；0 表示禁用（仅依赖低产出硬停与总超时）。
    #[serde(default = "default_no_mutation_stall_secs")]
    pub no_mutation_stall_secs: u64,

    /// 命令"空闲超时"（秒）：仅当连续 N 秒无任何输出且进程仍存活时才判定为
    /// "卡死/静默"，此时 run_command 自动转入后台执行（不硬杀）。默认 28800（8 小时），
    /// 合法区间 60..=28800；与 `run_command` 的单次执行上限对齐。
    #[serde(default = "default_command_idle_timeout_secs")]
    pub command_idle_timeout_secs: u64,

    /// Windows 上的默认命令体系：`git_bash`（默认）/ `powershell`。
    /// 由 CLI/GUI 写入 ToolContext；非 Windows 平台忽略。
    #[serde(default = "default_shell_kind")]
    pub default_shell: String,

    /// 任务完成前自动触发代码审查（子 Agent 编排，ModeAgent/PlanCheck）。
    /// 开启后，任务产生最终答复前会自动运行 repo_map + review 子代理校验并把小结回写。
    /// 默认关闭（避免额外模型成本）；开启需配置 SubagentManager。
    #[serde(default)]
    pub auto_review: bool,

    // v1.0.388：auto_codegraph_index / auto_codegraph_index_timeout_secs 已移除
    // （CodeGraph 整体下线）。旧 config.toml 中残留的这两个键会被 serde 默认忽略。
    /// 用户在设置中配置的模型上下文窗口（token 数，general.context_window）。
    ///
    /// 派发子代理时以此值的 **90%** 作为每个子代理的 token 预算
    /// （见 `subagent::compute_subagent_token_budget`）；
    /// None 时回退到模型元数据（router/provider 的 context_window）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_override: Option<usize>,

    /// P0-2：工具参数运行时校验是否采用严格的 additionalProperties 策略
    ///
    /// - false（默认）：按工具 schema 原样校验（Lenient），schema 未声明的额外
    ///   参数允许透传，保持与既有模型/工具的兼容；
    /// - true：schema 未显式声明 `additionalProperties` 时注入
    ///   `additionalProperties: false`，模型传入的未声明参数会在执行前被拒绝，
    ///   并以可恢复错误回灌模型（对齐 Pi / TypeBox 的默认严格风格）。
    #[serde(default)]
    pub strict_tool_param_validation: bool,

    /// 引擎归一 B0：是否发送 `AgentStreamEvent::ToolCallDelta`（流式工具参数增量）。
    ///
    /// 默认 false —— 只有需要「调用中」预览卡片的前端（TUI/Server adapter）开启，
    /// 避免给 GUI/REPL/evals 等既有消费者造成高频事件噪声。
    #[serde(default)]
    pub emit_tool_call_delta: bool,

    /// 引擎归一 B0：是否在终态前发送 `AgentStreamEvent::MessagesSynced`（权威历史回灌）。
    ///
    /// 默认 false —— GUI/REPL 已用 `run()` 返回值与 `install_messages_mirror()`；
    /// TUI/Server 这类「展示级历史 + 权威历史双副本」前端开启后由 adapter 整体替换。
    #[serde(default)]
    pub emit_messages_synced: bool,

    /// 图片卸载：单次请求最多保留的内联图片数（0 = 全部卸载）
    ///
    /// 投影只作用于**请求**，`messages` 永远保留原始图片；所以卸载不会让
    /// `/rewind`、导出或 UI 丢掉图片，只是旧图不再占每轮输入 token。
    /// 默认 4；需要保留更多时显式调大。
    #[serde(default = "default_max_inline_images")]
    pub max_inline_images: usize,

    /// 图片卸载：单次请求保留图片的 base64 总字节上限（默认 2MB）
    ///
    /// 与 `max_inline_images` 同时生效，先到者触发卸载；URL 图片按 0 字节计，
    /// 但仍占用图片张数配额。
    #[serde(default = "default_max_inline_image_bytes")]
    pub max_inline_image_bytes: usize,

    // ── P1（v1.0.618）：压缩能力增强 ──
    /// 摘要路由模型（provider/model，可选）。
    ///
    /// 对标 DSH `compaction-basic` 的 `summarizationProvider` + `summarizationModel`：
    /// 配置后，LLM 摘要调用使用此模型（可以是比主模型窗口更小更便宜的模型），
    /// 避免「摘要用主模型」的浪费。未配置时默认跟随「最近一条 assistant 消息
    /// 的来源模型」（DSH 行为），再回退到当前 provider 默认模型。
    /// 格式：`provider/model`（与 `auto_select_models` 条目同形态）。
    /// None = 跟随最近 assistant 来源模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_summarization_model: Option<String>,

    /// 按 provider/model 精确覆盖压缩策略（对标 DSH `modelPolicies`）。
    ///
    /// 匹配规则：`provider` 与 `model` 同时精确匹配（忽略大小写）才命中。
    /// 命中时：`threshold_ratio` / `headroom_tokens` / `retain_tokens` 覆盖全局默认；
    /// 未命中时：沿用 `compaction_threshold` / `context_window_override`。
    /// 例：小窗口模型（32K）单独一档 `threshold_ratio: 0.7, headroom_tokens: 4096`，
    /// 避免全局 65K headroom 直接吃掉窗口。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compaction_model_policies: Vec<ModelCompactionPolicy>,

    /// 渠道任务进度回发间隔（每完成 N 次迭代向消息渠道回发一条进度报告）。
    ///
    /// 长任务执行中，用户希望通过微信/钉钉等渠道随时知道进展。设为正整数时，
    /// agent 每跑满该数量的迭代（`InferenceStart` 轮次）就回发一条进度，内容
    /// 含迭代次数、工具调用次数、当前 TODO 进度（如「3/7」）。
    /// 默认 5；设为 0 表示关闭进度回发。
    /// 仅对消息渠道触发的任务生效（GUI 本地会话不受影响）。
    #[serde(default = "default_channel_progress_interval")]
    pub channel_progress_interval: usize,
}

fn default_channel_progress_interval() -> usize {
    5
}

fn default_auto_switch_model() -> bool {
    true
}

/// 按 provider/model 精确覆盖的压缩策略（对标 DSH `modelPolicies`）。
///
/// 所有字段均为 `Option`：未设置时沿用全局默认。`retain_ratio` 与 `retain_tokens`
/// 互斥（DSH 行为）；`headroom_tokens` 为 0 时要求 `retain_tokens` 显式设置。
#[derive(
    Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, schemars::JsonSchema,
)]
pub struct ModelCompactionPolicy {
    /// 精确匹配 provider（如 "deepseek"、"openai"、"ollama"）。
    pub provider: String,
    /// 精确匹配 model（如 "deepseek-chat"、"gpt-4o"）。
    pub model: String,

    /// 压缩阈值占窗口比例（0..=1）。未设置时沿用全局 `compaction_threshold`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_ratio: Option<f64>,

    /// 额外压力余量（token 数）。未设置时沿用全局默认 65536。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_tokens: Option<usize>,

    /// 保留段 token 预算（绝对值）。未设置时沿用全局 `RECENT_TAIL_*` 常量。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retain_tokens: Option<usize>,

    /// 摘要输出上限（token 数）。未设置时沿用 `COMPACTION_SUMMARY_MAX_TOKENS`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

impl AgentLoop {
    /// 检查点对话快照的消息形状（含消息稳定 id）。
    ///
    /// 自动写前检查点（`impl_step`）与轮次检查点（`run_loop`）共用一份实现：
    /// `ChatMessage` 的自定义 `Serialize` 有意不输出 `id`，若各自直接
    /// `serde_json::to_value(m)`，`/rewind` 恢复出的历史会丢掉全部稳定 id，
    /// 落盘时再按内容派生 → 导出条目与 `context_edit.target_id` 指向不存在的历史。
    pub(crate) fn conversation_snapshot_json(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        messages
            .iter()
            .map(|m| {
                crate::session_store::persisted_message_value(m).unwrap_or(serde_json::Value::Null)
            })
            .collect()
    }

    /// 工具执行失败时，对"同一归一化目标"跨轮累计连续失败次数，
    /// 并在达到阈值（3、6、9…）时注入换策略强提示。
    ///
    /// 成功或更换目标时由调用方复位计数器。
    fn record_consecutive_failed_target(&mut self, tool_name: &str, args: &serde_json::Value) {
        let wd = self.executor.context().working_dir.clone();
        let key = sinocode_tools::executor::normalize_tool_identity(tool_name, args, &wd);
        if self.state.consecutive_failed_key.as_deref() == Some(key.as_str()) {
            self.state.consecutive_failed_count =
                self.state.consecutive_failed_count.saturating_add(1);
        } else {
            self.state.consecutive_failed_key = Some(key.clone());
            self.state.consecutive_failed_count = 1;
        }
        let n = self.state.consecutive_failed_count;
        if n >= 3 && n.is_multiple_of(3) {
            let hint = format!(
                "检测到你对同一目标 '{key}' 已连续 {n} 次操作失败：该目标路径可能不存在，或你的方法有误。\
                 请立即停止对同一目标的重复尝试；先用 search_files 或 list_directory 探查真实存在的路径 \
                 （不要臆造路径），确认结果后再继续下一步，不要用换一种写法重复相同路径。"
            );
            self.messages.push(ChatMessage::system(&hint));
            if n >= 6 {
                info!(
                    "防幻觉失速检测：同一目标 '{}' 连续失败 {} 次，建议用户介入",
                    key, n
                );
            }
        }
    }
}

impl Default for AgentLoopConfig {
    fn default() -> Self {
        Self {
            max_iterations: 200,
            inference_timeout_secs: 120,
            agent_timeout_secs: default_agent_timeout_secs(),
            // v1.0.282：压缩阈值 150k→100k。实测长会话在跨多个无关任务后首轮推理可达
            // ~120k token（本会话简单 SQL 修复即 121k 起步）：上下文越大每次推理越慢、越贵，
            // 且会显著削弱模型聚焦导致反复重读同一文件（42 次迭代/260 万 token 的根因之一）。
            // 提前压缩既能摊薄每次推理成本，也让模型在处理新任务时从精简聚焦的上下文起步。
            compaction_threshold: 100_000,
            auto_approve_low_risk: true,
            permission_mode: "recommended".to_string(),
            plan_mode: false,
            gui_surface: false,
            output_style: OutputStyle::Default,
            agent_effort_level: AgentEffortLevel::default(),
            reasoning_effort_override: None,
            trusted_tools: HashSet::new(),
            tool_permissions: HashMap::new(),
            circuit_breaker_config: None,
            auto_lint_after_edit: false,
            auto_test_after_edit: false,
            auto_commit_after_task: false,
            auto_fix_after_edit: false,
            extended_thinking: ExtendedThinkingConfig::default(),
            show_international_models: false,
            goal_judge_model: None,
            goal_judge_before_stop: true,
            cost_cap: None,
            token_cap: None,
            autonomous_mode: false,
            stream_idle_timeout_secs: default_stream_idle_timeout_secs(),
            thinking_only_timeout_secs: default_thinking_only_timeout_secs(),
            max_consecutive_no_content_iterations: default_max_consecutive_no_content_iterations(),
            max_low_output_iterations: default_max_low_output_iterations(),
            no_content_wall_clock_timeout_secs: default_no_content_wall_clock_timeout_secs(),
            no_mutation_stall_secs: default_no_mutation_stall_secs(),
            command_idle_timeout_secs: default_command_idle_timeout_secs(),
            default_shell: default_shell_kind(),
            auto_review: false,
            context_window_override: None,
            strict_tool_param_validation: true,
            emit_tool_call_delta: false,
            emit_messages_synced: false,
            max_inline_images: default_max_inline_images(),
            max_inline_image_bytes: default_max_inline_image_bytes(),
            compaction_summarization_model: None,
            compaction_model_policies: Vec::new(),
            channel_progress_interval: default_channel_progress_interval(),
            auto_switch_model: default_auto_switch_model(),
        }
    }
}

impl AgentLoopConfig {
    /// 把历史版本持久化下来的 `max_low_output_iterations = 64` 迁移到当前默认值。
    ///
    /// v1.0.352–v1.0.602 的默认值是 64，用户配置一旦被 GUI 整份写回，就会显式
    /// 留下这一行；serde 的 `default` 只对缺失键生效，因此新默认 16 永远无法
    /// 覆盖它。2026-12-05 21:26 会话正是以 64 运行，60 轮只读空转都没到硬停。
    ///
    /// **只改内存，不直接改写用户文件**：调用方（`SinoCodeConfig::from_merged_value`
    /// / `load_from_file`）负责记录警告；用户下次保存配置时自然落盘新值。
    /// 返回是否发生了迁移，供调用方决定是否告警。
    pub fn migrate_legacy_low_output_threshold(&mut self) -> bool {
        if self.max_low_output_iterations == LEGACY_MAX_LOW_OUTPUT_ITERATIONS {
            self.max_low_output_iterations = default_max_low_output_iterations();
            true
        } else {
            false
        }
    }

    /// 把历史默认 `max_consecutive_no_content_iterations = 8` 迁移到当前默认 64。
    ///
    /// 用户规则（2026-12-17）：只有"原模型无法提供服务"（认证/429/连通性/
    /// 模型不可用）与"连续 64 次迭代无实质产出"两类原因才允许自动切换模型。
    /// 旧默认 8 太激进——思考型模型常常连续多轮只有思考或换参数的工具调用，
    /// 仍在正常推进却被换掉（实测 qwen4-max 在第 8 轮被切到 deepseek 备用模型）。
    ///
    /// 与 [`Self::migrate_legacy_low_output_threshold`] 同口径：GUI/CLI 保存
    /// 配置时会把整份结构写回，serde 的 `default` 只对缺失键生效，磁盘上的
    /// `max_consecutive_no_content_iterations = 8` 会一直覆盖新默认。
    /// **只改内存，不直接改写用户文件**；返回是否发生了迁移，供调用方告警。
    pub fn migrate_legacy_no_content_threshold(&mut self) -> bool {
        if self.max_consecutive_no_content_iterations
            == LEGACY_MAX_CONSECUTIVE_NO_CONTENT_ITERATIONS
        {
            self.max_consecutive_no_content_iterations =
                default_max_consecutive_no_content_iterations();
            true
        } else {
            false
        }
    }

    /// 校验配置字段的边界合法性
    ///
    /// 在配置加载后调用，防止用户通过 TOML 配置非法值导致 Agent 行为异常：
    /// - `max_iterations` 为 0 会导致立即退出，过大（>10000）可能失控
    /// - `inference_timeout_secs` 为 0 会导致即时超时
    /// - `compaction_threshold` 过小会导致每轮都压缩，过大可能导致 OOM
    /// - `permission_mode` 必须是已知的枚举值
    /// - `cost_cap` / `token_cap` 若设置必须为正数
    pub fn validate(&self) -> Result<(), CoreError> {
        use CoreError::ContextError;

        if self.max_iterations == 0 {
            return Err(ContextError(
                "AgentLoopConfig.max_iterations 不能为 0（会导致 Agent 立即退出）".to_string(),
            ));
        }
        if self.max_iterations > 10000 {
            return Err(ContextError(format!(
                "AgentLoopConfig.max_iterations 过大（{}），最大允许 10000",
                self.max_iterations
            )));
        }
        if self.inference_timeout_secs == 0 {
            return Err(ContextError(
                "AgentLoopConfig.inference_timeout_secs 不能为 0（会导致即时超时）".to_string(),
            ));
        }
        if self.inference_timeout_secs > 3600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.inference_timeout_secs 过大（{}s），最大允许 3600s",
                self.inference_timeout_secs
            )));
        }
        if self.agent_timeout_secs == 0 {
            return Err(ContextError(
                "AgentLoopConfig.agent_timeout_secs 不能为 0（会导致 Agent 立即超时退出）"
                    .to_string(),
            ));
        }
        if self.agent_timeout_secs > 172_800 {
            return Err(ContextError(format!(
                "AgentLoopConfig.agent_timeout_secs 过大（{}s），最大允许 172800s（48h）",
                self.agent_timeout_secs
            )));
        }
        if self.compaction_threshold < 1000 {
            return Err(ContextError(format!(
                "AgentLoopConfig.compaction_threshold 过小（{}），最小允许 1000（低于此值每轮都压缩）",
                self.compaction_threshold
            )));
        }
        if self.compaction_threshold > 2_000_000 {
            return Err(ContextError(format!(
                "AgentLoopConfig.compaction_threshold 过大（{}），最大允许 2000000（可能导致 OOM）",
                self.compaction_threshold
            )));
        }
        // permission_mode 枚举校验
        match self.permission_mode.as_str() {
            "strict" | "recommended" | "relaxed" | "full" => {}
            other => {
                return Err(ContextError(format!(
                    "AgentLoopConfig.permission_mode '{}' 无效，必须是 strict/recommended/relaxed/full 之一",
                    other
                )));
            }
        }
        // cost_cap 若设置必须为正数
        if let Some(cap) = self.cost_cap {
            if cap <= 0.0 {
                return Err(ContextError(format!(
                    "AgentLoopConfig.cost_cap 必须为正数，当前: {}",
                    cap
                )));
            }
        }
        // token_cap 若设置必须为正数
        if let Some(cap) = self.token_cap {
            if cap == 0 {
                return Err(ContextError(
                    "AgentLoopConfig.token_cap 必须为正数，当前: 0".to_string(),
                ));
            }
        }
        // stream_idle_timeout_secs 校验（0 表示禁用，允许；过大则警告）
        if self.stream_idle_timeout_secs > 600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.stream_idle_timeout_secs 过大（{}s），最大允许 600s（10分钟）",
                self.stream_idle_timeout_secs
            )));
        }
        // thinking_only_timeout_secs 校验（0 表示禁用，允许；过大则警告）
        if self.thinking_only_timeout_secs > 600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.thinking_only_timeout_secs 过大（{}s），最大允许 600s（10分钟）",
                self.thinking_only_timeout_secs
            )));
        }
        // max_consecutive_no_content_iterations 校验（0 表示禁用，允许；过大则警告）
        if self.max_consecutive_no_content_iterations > 100 {
            return Err(ContextError(format!(
                "AgentLoopConfig.max_consecutive_no_content_iterations 过大（{}），最大允许 100",
                self.max_consecutive_no_content_iterations
            )));
        }
        // no_content_wall_clock_timeout_secs 校验（0 表示禁用，允许；过大则警告）
        if self.no_content_wall_clock_timeout_secs > 3600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.no_content_wall_clock_timeout_secs 过大（{}s），最大允许 3600s（1小时）",
                self.no_content_wall_clock_timeout_secs
            )));
        }
        // no_mutation_stall_secs 校验（0 表示禁用，允许；两倍阈值会触发恢复，
        // 因此上限与单次墙钟一致，避免配置出 2 小时以上的无写死等）
        if self.no_mutation_stall_secs > 3600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.no_mutation_stall_secs 过大（{}s），最大允许 3600s（1小时）",
                self.no_mutation_stall_secs
            )));
        }
        // command_idle_timeout_secs 校验：必须落在 60..=28800（8h），否则警告。
        // 运行期 getter（command_idle_timeout()）与 GUI set_config 已做实时钳制，
        // 此处仅日志告警，不在此 &self 校验中就地写入。
        if !(60..=28_800).contains(&self.command_idle_timeout_secs) {
            let clamped = self.command_idle_timeout_secs.clamp(60, 28_800);
            warn!(
                "AgentLoopConfig.command_idle_timeout_secs={} 越界，运行期会钳制到 {}（合法区间 60..=28800）",
                self.command_idle_timeout_secs, clamped
            );
        }

        // P1（v1.0.618）：压缩模型策略表校验
        // - threshold_ratio 必须在 (0, 1]
        // - headroom_tokens / retain_tokens / max_tokens 若设置必须为正
        // - 同一 provider/model 不允许重复（DSH 行为）
        let mut seen_policies: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        for (i, p) in self.compaction_model_policies.iter().enumerate() {
            if p.provider.is_empty() || p.model.is_empty() {
                return Err(ContextError(format!(
                    "AgentLoopConfig.compaction_model_policies[{}]: provider 与 model 必须非空",
                    i
                )));
            }
            if let Some(r) = p.threshold_ratio {
                if !r.is_finite() || r <= 0.0 || r > 1.0 {
                    return Err(ContextError(format!(
                        "AgentLoopConfig.compaction_model_policies[{}].threshold_ratio={} 必须在 (0, 1] 区间",
                        i, r
                    )));
                }
            }
            for (name, v) in [
                ("headroom_tokens", p.headroom_tokens),
                ("retain_tokens", p.retain_tokens),
            ] {
                if let Some(v) = v {
                    if v == 0 {
                        return Err(ContextError(format!(
                            "AgentLoopConfig.compaction_model_policies[{}].{} 必须为正整数",
                            i, name
                        )));
                    }
                }
            }
            if let Some(v) = p.max_tokens {
                if v == 0 {
                    return Err(ContextError(format!(
                        "AgentLoopConfig.compaction_model_policies[{}].max_tokens 必须为正整数",
                        i
                    )));
                }
            }
            let key = (
                p.provider.to_ascii_lowercase(),
                p.model.to_ascii_lowercase(),
            );
            if !seen_policies.insert(key.clone()) {
                return Err(ContextError(format!(
                    "AgentLoopConfig.compaction_model_policies[{}]: 重复的 provider/model 组合 '{}'/'{}'",
                    i, key.0, key.1
                )));
            }
        }

        Ok(())
    }
}

/// Agent Loop 执行状态
///
/// 包含当前状态、迭代计数、错误信息等运行时信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLoopState {
    /// 当前状态
    pub state: AgentState,

    /// 当前迭代次数
    pub iteration: usize,

    /// 上一个状态（用于回滚）
    pub previous_state: Option<AgentState>,

    /// 错误信息（仅在 Error 状态时有值）
    pub error_message: Option<String>,

    /// 是否正在等待用户输入
    pub waiting_for_user: bool,

    /// 连续压缩次数（防止压缩循环无限循环）
    pub consecutive_compactions: usize,

    /// R21-FIX-003: 压缩后剩余的"额外容忍次数"。
    /// 每次压缩后设为 3，LLM 返回纯文本（无 tool_calls）时递减。
    /// 在此计数器归零前，should_continue 的 stop_reminder 检查被豁免——
    /// 即使 task_tree 已空也强制注入 continue 提醒，给模型足够机会
    /// 回忆起压缩前的挂起任务（如"还没执行 simulation 脚本"）。
    #[serde(default)]
    pub compaction_tolerance_remaining: u8,

    /// 上一次上下文压缩是否"零删减"（压缩后消息数未减少，如 LLM 摘要降级+规则压缩
    /// 因 tool 配对失败/对话段已小于 keep_recent 而原样返回）。
    /// 用于抑制连续空转压缩：若导航到 BuildingPrompt 时发现刚压缩过却零删减，
    /// 说明本轮不再有可压缩空间，跳过强制重新压缩，交给下方 4 层管线做字符级裁剪，
    /// 避免反复注入强制续行消息、反复提示"正在执行上下文压缩"而造成的空转循环。
    #[serde(default)]
    pub compaction_no_reduction: bool,

    /// 最近 N 次工具调用签名（用于循环检测）
    /// R3b-5: 使用 VecDeque 替代 Vec，使 pop_front() 为 O(1) 而非 O(n)
    #[serde(default)]
    pub recent_tool_signatures: VecDeque<String>,

    /// 循环检测阈值（连续重复次数）
    #[serde(default)]
    pub loop_detection_threshold: usize,

    /// 已失败的方案（用于策略降级）
    #[serde(default)]
    pub failed_approaches: Vec<String>,

    /// 循环检测计数器
    #[serde(default)]
    pub loop_detection_count: usize,

    /// E2: 连续工具调用失败次数（Mistake Limits）
    ///
    /// 对标 Cline v3.76 的 mistake limits：工具执行失败时递增
    /// 成功时归零。超过 MAX_CONSECUTIVE_TOOL_FAILURES 时自动停止 agent 循环，
    /// 避免模型反复尝试同一失败操作浪费 token。
    #[serde(default)]
    pub consecutive_tool_failures: u32,

    /// 防幻觉路径失速检测 —— 最近一次失败的"工具+归一化目标"键。
    ///
    /// 背景：当模型（尤其小模型）陷入对同一不存在路径的反复尝试时
    /// （如本案例中对 `E:/.../.cncodeskills/.../SKILL.md` 连续失败 28 轮），
    /// 由于 `FileNotFound` 被标为 `is_recoverable()`（1.0.194），不会递增
    /// `consecutive_tool_failures`，Doom Loop 又因"中间穿插其它调用/参数书写变体"
    /// 而无法识别连续重复，导致模型无感知空转、context 线性膨胀烧掉大量 token。
    ///
    /// 应对：对"同一归一化目标"跨轮累计连续失败，达到阈值即注入强提示，
    /// 强制模型换方法（先 search_files/list_directory 探查真实路径），避免无限空转。
    /// 成功或更换目标时立即复位，不影响正常探索；既不弹权限框打扰用户，
    /// 也不中途打断批次孤儿化其它 tool_calls。
    #[serde(default)]
    pub consecutive_failed_key: Option<String>,

    /// 上述失败键的连续失败次数。
    #[serde(default)]
    pub consecutive_failed_count: u32,

    /// 无进展空转检测 —— 「同一个调用原样重发」的连续失败计数。
    ///
    /// 与 [`Self::consecutive_failed_key`] 的区别是它**不随穿插的成功而复位**：
    /// 那个键按归一化目标（工具+路径）计数，任一其它调用成功即归零，因此抓不住
    /// 「坏参数调用 → 穿插一次 read_file 成功 → 再发同一个坏调用」这种循环
    /// （2026-11-04 会话实测连续 49 次，提示 0 次触发）。本计数只认工具、参数、
    /// 报错三者逐字相同的失败，正是「原样重发必然得到同样结果」的纯无进展形态。
    ///
    /// 达到 [`IDENTICAL_FAILURE_HINT_AT`] 注入一次提醒，达到
    /// [`IDENTICAL_FAILURE_HARD_STOP`] 由 `tool_failure_limit_reached` 终止本轮循环。
    #[serde(default)]
    pub identical_failure: IdenticalFailureStreak,

    /// 连续推理超时次数（超过阈值后终止循环）
    /// 持久化到会话数据中，确保会话恢复后不会丢失超时历史
    #[serde(default)]
    pub consecutive_timeouts: usize,

    /// 是否已注入过 max_iterations 收尾提示
    /// maxSteps 机制：达到上限时给模型一次收尾机会
    #[serde(default)]
    pub max_iterations_nudge_injected: bool,

    /// 任务意图续写次数计数器（限制 autoContinueInvalidOutput 的重试次数）
    /// INVALID_OUTPUT_CONTINUATION_LIMIT
    #[serde(default)]
    pub invalid_output_continuation_count: usize,

    /// 断路器（随会话持久化，重启后恢复熔断状态）
    ///
    /// M5 修复：此前为 `#[serde(default, skip)]` 导致进程重启后熔断状态丢失，
    /// 已熔断的下游会在重启后立即被冲击。现在参与序列化，跟随 SessionData 持久化。
    #[serde(default)]
    pub circuit_breaker: CircuitBreaker,

    /// 任务步骤计划（任务进度栏的勾选式清单）：有序步骤描述 + 已确定完成的步骤数
    #[serde(default)]
    pub task_steps: Vec<String>,
    #[serde(default)]
    pub task_current: usize,
    /// 任务步骤状态（与 task_steps 平行，值: pending/in_progress/completed）
    /// 由 todo_write 工具同步，用于合并更新时准确计算已完成步数
    #[serde(default)]
    pub task_step_statuses: Vec<String>,

    /// Hook 管理器（可选，用于在 Agent 执行过程中触发 Hooks）
    #[serde(skip)]
    pub hook_manager: Option<Arc<tokio::sync::RwLock<HookManager>>>,

    /// 累计输入 Token 数（整个 run() 期间）
    #[serde(default)]
    pub total_input_tokens: u64,

    /// 累计输出 Token 数（整个 run() 期间）
    #[serde(default)]
    pub total_output_tokens: u64,

    /// 累计缓存命中读取的输入 Token 数（整个 run() 期间）
    ///
    /// 累加 provider 返回的 `usage.cache_read_input_tokens`（Anthropic 的
    /// cache_read_input_tokens；OpenAI 系经 Usage 自定义反序列化归并的
    /// cached_tokens/prompt_cache_hit_tokens）。
    #[serde(default)]
    pub cache_read_input_tokens: u64,

    /// 累计估算费用（美元）
    #[serde(default)]
    pub total_cost_usd: f64,

    /// 累计工具调用次数
    #[serde(default)]
    pub tool_call_count: u64,

    /// 累计**有效工作**工具调用次数（排除记账/轮询类工具）。
    ///
    /// Goal Gate 的「拦截后无新工作才放行」闩锁以此计数为准：todo_write /
    /// read_tool_result 等调用是模型对续写提示的机械应答或对后台批次的
    /// 空轮询，不代表任务推进（见 [`heuristics::is_bookkeeping_tool`]）。
    /// 2026-11-16 21:02 会话实证：以全量 tool_call_count 为口径时，模型
    /// 每轮 todo_write + 轮询都会重开闩锁，死循环 58 轮才到反应上限。
    #[serde(default)]
    pub work_tool_call_count: u64,

    /// E3: 按工具名聚合的 Token 成本统计（用于 /tools-audit 审计）
    ///
    /// 对标 `/tools-audit`：每次工具执行后
    /// 按工具名为 key 累加 input_tokens（args 序列化 token 估算）、
    /// output_tokens（结果 content token 估算）、call_count 和 truncated_count。
    #[serde(default)]
    pub per_tool_token_stats: HashMap<String, ToolTokenStat>,

    /// Think-only 重试次数（模型只返回思考内容，无文本/工具）
    /// autoContinueInvalidOutput
    #[serde(default)]
    pub think_only_retries: u32,

    /// 空响应重试次数（模型返回空内容）
    #[serde(default)]
    pub invalid_retries: u32,

    /// 文本工具调用重试次数（模型用文字描述工具而非使用 API）
    #[serde(default)]
    pub text_tool_call_retries: u32,

    /// 模型错误重试次数（finish_reason=error）
    #[serde(default)]
    pub failed_retries: u32,

    /// 所有工具调用均无效的连续次数（InvalidTool 全部被过滤后仍返回无效工具名）
    /// 防止模型进入 "has_tool_calls=true 但全无效 → 空转重试 → has_tool_calls=true..." 死循环
    #[serde(default)]
    pub all_invalid_tool_runs: u32,

    /// Goal Gate 反应次数（模型声称完成但启发式判定未完成时注入续写提示）
    /// MAX_GOAL_REACT=12，超过后允许停止。
    /// 与 think_only_retries 等步骤级重试不同，Goal Gate 是任务级的，
    /// 在 StepClassification::Final 时触发，检查任务是否真正完成。
    #[serde(default)]
    pub goal_gate_react_count: u32,

    /// 任务级重试次数（整个任务失败后的重试计数）
    /// 三层 Retry 机制中的 Layer 3（processor visible retry）。
    /// 步骤级重试（think_only_retries 等）是 Layer 1，任务级重试是 Layer 2。
    /// 当步骤级重试耗尽或推理失败时，触发任务级重试：
    /// - 重置所有步骤级计数器
    /// - 清除断路器和 failed_approaches
    /// - 注入"任务重试"提示，回到 BuildingPrompt
    #[serde(default)]
    pub task_retry_count: u32,

    /// Task Gate 反应次数（对标 MiMo-Code 的 MAX_TASK_GATE_MAIN_REACT=3）
    ///
    /// 当模型声称完成但 task_tree 中仍有未完成任务时，注入 nudge 提示。
    /// 超过 MAX_TASK_GATE_REACT 后允许停止，避免无限循环。
    #[serde(default)]
    pub task_gate_react_count: u32,

    /// Text Loop 恢复次数（对标 MiMo-Code 的 TEXT_LOOP_MAX_RECOVERY=2）
    ///
    /// 当检测到模型输出文本循环时，注入 MILD/STRONG 两级提示。
    /// 超过 TEXT_LOOP_MAX_RECOVERY 后终止任务。
    #[serde(default)]
    pub text_loop_recovery_count: u32,

    /// Text N-gram 恢复次数（对标 MiMo-Code 的 TEXT_NGRAM_MAX_RECOVERY=2）
    ///
    /// 当检测到模型输出 N-gram 异常重复时，注入 REMIND/REPLAN 两级提示。
    /// 超过 TEXT_NGRAM_MAX_RECOVERY 后终止任务。
    /// ngram 与空链接刷屏（empty_link）共用此预算。
    #[serde(default)]
    pub text_ngram_recovery_count: u32,

    /// JS 泄漏/占位符退化恢复次数（v1.0.384 起独立计数）
    ///
    /// 历史上 js_leak 复用 `text_ngram_recovery_count`，导致两类无关检测共享
    /// 2 次配额：合法报告被 js_leak 误判 + 一次真实 ngram 恢复即可超限终止任务。
    /// 现独立计数，上限 `JS_LEAK_MAX_RECOVERY`。
    #[serde(default)]
    pub js_leak_recovery_count: u32,

    /// 输出异常恢复次数（v1.0.388）：模型自造 `<system-reminder>` 空回复，
    /// 或把系统提示词原文当正文回显。独立计数，上限 `OUTPUT_ANOMALY_MAX_RECOVERY`。
    #[serde(default)]
    pub output_anomaly_recovery_count: u32,

    /// R15-F4: 当前 Agent 模式（Build/Plan/Compose/Review/Debug）
    /// 用于在工具执行层强制白名单约束
    #[serde(default)]
    pub agent_mode: AgentMode,

    /// 上下文超限自动压缩重试计数器（context_limit_retries）
    ///
    /// 当 provider 返回上下文超限错误时，自动触发压缩并重试推理。
    /// 成功推理后归零。超过 MAX_CONTEXT_LIMIT_RETRIES 后放弃重试。
    #[serde(default)]
    pub context_limit_retries: u32,

    // =========================================================================
    // Plan-Boundary Compaction（SoL-Pi 对齐 #11 P1-2）
    //
    // 核心思想：只在 todo_write 标记 step 完成（boundary）时才允许触发 compaction。
    // 避免"任务半途中压缩导致挂起操作丢失"，同时让压缩有明确的语义边界。
    //
    // 触发条件（与现有 needs_compaction_for_messages 管线融合）：
    //   1. pending_boundary 存在（本轮有 step 被标记为 completed）
    //   2. context_tokens >= compaction_threshold - window_reserve (默认 16384)
    //   3. 简化版 economics：已跑过 ≥1 个 boundary（任务在推进中），且当前 context 超 60%
    // =========================================================================
    /// 当前 boundary 内累计的 turn 数（每轮 agent loop 递增）
    /// 一个 boundary = 两个 todo_write completed 之间的 turn 区间
    #[serde(default)]
    pub current_boundary_turns: usize,

    /// 历史每个已完成 boundary 的 turn 数（用于预估未来还需要多少 turn）
    /// Pi 叫 completedBoundaryRequestCounts
    #[serde(default)]
    pub completed_boundary_request_counts: Vec<usize>,

    /// 等待下一个 turn_end 再判断 compaction 的 pending boundary
    /// todo_write 检测到 step 完成时设为 Some(completed_count)，turn_end 时消费
    #[serde(default, skip)]
    pub pending_boundary: Option<usize>,

    /// 上一次已知的 todos 状态（序列化的 statuses 数组，用于检测 completed 状态变化）
    #[serde(default, skip)]
    pub last_todos_json: Option<String>,

    /// 已执行过的 plan-boundary compaction 次数（区分 first vs subsequent）
    #[serde(default)]
    pub plan_boundary_compaction_count: usize,

    /// v1.0.414：上下文 token 估算的真实 usage 锚点（对标 Pi estimate.ts）。
    ///
    /// 进程内瞬态：成功推理后以 API 上报 usage 锚定前缀，压缩阈值判定改为
    /// 「锚点 total_tokens + 尾部增量」；压缩/rewind 等前缀变更后置 None，
    /// 指纹失配时估算函数自动回退全量词法路径。不持久化（会话恢复后首轮
    /// 无锚点，走全量估算，下一次成功推理即重新建立）。
    #[serde(skip)]
    pub token_anchor: Option<crate::token_counter::ContextTokenAnchor>,
}

impl fmt::Display for AgentLoopState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "AgentLoopState {{")?;
        writeln!(f, "  状态: {}", self.state)?;
        writeln!(f, "  迭代次数: {}", self.iteration)?;
        writeln!(f, "  等待用户输入: {}", self.waiting_for_user)?;
        writeln!(f, "  连续压缩次数: {}", self.consecutive_compactions)?;
        writeln!(f, "  最近工具签名数: {}", self.recent_tool_signatures.len())?;
        writeln!(f, "  循环检测阈值: {}", self.loop_detection_threshold)?;
        writeln!(f, "  失败方案数: {}", self.failed_approaches.len())?;
        writeln!(f, "  循环检测计数: {}", self.loop_detection_count)?;
        writeln!(f, "  连续工具失败: {}", self.consecutive_tool_failures)?;
        writeln!(
            f,
            "  工具Token审计: {} 个工具",
            self.per_tool_token_stats.len()
        )?;
        writeln!(f, "  断路器状态: {:?}", self.circuit_breaker.state())?;
        writeln!(f, "}}")
    }
}

/// 「同一调用原样重发」的空转计数，挂在 [`AgentLoopState::identical_failure`]。
///
/// 单独成结构体是为了让状态在多处逐字构造（`construct.rs` / `state_machine.rs` /
/// `step_infer.rs`）只需带上一个 `identical_failure` 字段，日后加维度不再扩散。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IdenticalFailureStreak {
    /// 最近一次失败的「工具 + 参数」签名（`fnv1a64` 十六进制串）。
    #[serde(default)]
    pub target: Option<String>,

    /// 上述失败的报错签名；与 target 同时相同才算一次原样重发。
    ///
    /// 报错入签名是因为同参数遇到不同错误（先「文件被占用」、后「缺少 content」）
    /// 说明情况在变，不该被当成空转累加。
    #[serde(default)]
    pub err: Option<String>,

    /// 连续次数（签名变化即重置为 1）。
    #[serde(default)]
    pub count: u32,

    /// 是否已就当前签名注入过提醒。
    ///
    /// 只注入一次：达到升级阈值后每次失败都推一条同文系统提示，既淹没报错本身，
    /// 也让模型读到一堆重复提示而没有新信息。
    #[serde(default)]
    pub hint_injected: bool,
}

impl AgentLoopState {
    /// 记录一次工具失败，返回「同工具 + 同参数 + 同报错」的连续失败次数。
    ///
    /// 签名用 [`crate::tool_intent_log::fnv1a64`] 而非 `DefaultHasher`：后者带进程级
    /// 随机种子，而本计数随会话持久化，恢复后要能接着上一次的次数继续数。
    pub(crate) fn record_identical_failure(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
        err_msg: &str,
    ) -> u32 {
        let target = IdenticalFailureStreak::target_of(tool_name, args);
        let err = crate::tool_intent_log::fnv1a64(err_msg);
        let streak = &mut self.identical_failure;
        if streak.target.as_deref() == Some(target.as_str())
            && streak.err.as_deref() == Some(err.as_str())
        {
            streak.count = streak.count.saturating_add(1);
        } else {
            streak.target = Some(target);
            streak.err = Some(err);
            streak.count = 1;
            streak.hint_injected = false;
        }
        streak.count
    }

    /// 同一「工具 + 参数」的成功执行作废当前空转签名；其它工具的成功**不**触碰它。
    ///
    /// 只看工具与参数、不看报错：这条调用既然成功了，此前那些失败就不再说明模型
    /// 无进展（典型场景：命令因文件被占用失败一次，重试即成功）。若连其它工具的
    /// 成功也一并清零，就退化成 `consecutive_failed_key` 那种「穿插一次 read_file
    /// 即归零」、对 49 次原样重发毫无感知的失效方式。
    pub(crate) fn clear_identical_failure_on_success(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) {
        if self.identical_failure.target.as_deref()
            == Some(IdenticalFailureStreak::target_of(tool_name, args).as_str())
        {
            self.identical_failure = IdenticalFailureStreak::default();
        }
    }
}

impl IdenticalFailureStreak {
    fn target_of(tool_name: &str, args: &serde_json::Value) -> String {
        format!(
            "{tool_name}\u{0}{}",
            crate::tool_intent_log::fnv1a64(&args.to_string())
        )
    }
}

impl Default for AgentLoopState {
    fn default() -> Self {
        Self {
            state: AgentState::Idle,
            iteration: 0,
            previous_state: None,
            error_message: None,
            waiting_for_user: true,
            consecutive_compactions: 0,
            compaction_tolerance_remaining: 0,
            compaction_no_reduction: false,
            recent_tool_signatures: VecDeque::new(),
            loop_detection_threshold: 3,
            failed_approaches: Vec::new(),
            loop_detection_count: 0,
            consecutive_tool_failures: 0,
            consecutive_failed_key: None,
            consecutive_failed_count: 0,
            identical_failure: Default::default(),
            consecutive_timeouts: 0,
            max_iterations_nudge_injected: false,
            invalid_output_continuation_count: 0,
            circuit_breaker: CircuitBreaker::new(CircuitBreakerConfig::default()),
            hook_manager: None,
            task_steps: Vec::new(),
            task_current: 0,
            task_step_statuses: Vec::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            cache_read_input_tokens: 0,
            total_cost_usd: 0.0,
            tool_call_count: 0,
            work_tool_call_count: 0,
            per_tool_token_stats: HashMap::new(),
            think_only_retries: 0,
            invalid_retries: 0,
            text_tool_call_retries: 0,
            failed_retries: 0,
            all_invalid_tool_runs: 0,
            goal_gate_react_count: 0,
            task_retry_count: 0,
            task_gate_react_count: 0,
            text_loop_recovery_count: 0,
            text_ngram_recovery_count: 0,
            js_leak_recovery_count: 0,
            output_anomaly_recovery_count: 0,
            agent_mode: AgentMode::Build,
            context_limit_retries: 0,
            current_boundary_turns: 0,
            completed_boundary_request_counts: Vec::new(),
            pending_boundary: None,
            last_todos_json: None,
            plan_boundary_compaction_count: 0,
            token_anchor: None,
        }
    }
}

/// Agent Loop 执行引擎
///
/// 这是 SinoCode 的核心，负责管理 Agent 的状态转换和执行流程。
/// 通过集成 `ModelProvider` 和 `ToolExecutor`，驱动完整的 Agent 循环：
/// 接收用户消息 → 构建 Prompt → 调用模型 → 解析响应 →
/// 如果有工具调用则执行工具 → 循环直到模型返回最终回复。
///
/// # 架构
///
/// ```text
/// AgentLoop
///   ├── ModelProvider (Arc<dyn>)  → 模型推理
///   ├── ToolExecutor (Arc)        → 工具执行
///   ├── ContextManager            → 上下文管理
///   └── event_tx (mpsc::Sender)   → 流式事件输出
/// ```
///
/// # 使用示例
///
/// ```ignore
/// use std::sync::Arc;
/// use sinocode_core::agent::{AgentLoop, AgentLoopConfig, AgentStreamEvent};
/// use sinocode_models::provider::OpenAiProvider;
/// use sinocode_tools::executor::ToolExecutor;
///
/// let provider = Arc::new(OpenAiProvider::new(config)?);
/// let executor = Arc::new(ToolExecutor::new(registry, context));
/// let config = AgentLoopConfig::default();
///
/// let agent = AgentLoop::new(config, provider, executor);
///
/// // 启动 Agent，获取事件接收器
/// let event_rx = agent.subscribe();
///
/// // 在后台运行 Agent
/// let handle = tokio::spawn(async move {
///     agent.run("请帮我创建一个 Rust 项目".to_string()).await
/// });
///
/// // 消费流式事件
/// while let Ok(event) = event_rx.recv().await {
///     match event {
///         AgentStreamEvent::Token(token) => print!("{}", token),
///         AgentStreamEvent::Done { output } => println!("\n完成: {:?}", output),
///         _ => {}
///     }
/// }
/// ```
/// 写工具重复失败熔断单条记录（D2，对齐 Reasonix `repeatFailureRecord`）
#[derive(Debug, Clone)]
struct WriteFailureRecord {
    /// 连续失败次数
    count: u8,
    /// 失败分类（如 `old_string_not_found` / `old_string_not_unique` / 首行错误文案）
    err_class: String,
    /// 归一化后的受影响文件路径（用于"同路径写成功后清除"）
    paths: Vec<String>,
    /// 是否为可精确复核的状态类失败（阻塞前先读文件复核锚点）
    state_recheck: bool,
}

/// 一次「失败了还没补回」的文件改动尝试（Goal Gate 收尾拦截用）
#[derive(Debug, Clone)]
struct PendingFailedMutation {
    /// 发起改动的工具名（提示里回显，便于模型定位是哪次调用）
    tool_name: String,
    /// 展示用目标：归一化路径；参数推不出路径时为 `"<未指定目标>"`
    target: String,
    /// 错误首行摘要（截断到 160 字符，避免整段报错撑大续写提示）
    error: String,
}

/// 一次运行内的系统变更台账条目。
///
/// 来源：`run_command` 成功且 `classify_system_mutation` 认出的 Windows 系统变更。
/// 运行时字段，不进 `AgentLoopState` 快照：GUI 每轮用户消息都会重建 AgentLoop，
/// 而回读门禁针对的是"本轮刚改完就宣称完成"，跨轮保留反而会误伤。
#[derive(Debug, Clone)]
struct SystemMutation {
    seq: u64,
    kind: String,
    target: String,
    expect: Option<String>,
    verified: bool,
    needs_reboot: bool,
    command: String,
}

pub struct AgentLoop {
    /// 当前执行状态
    state: AgentLoopState,

    /// 配置
    config: AgentLoopConfig,

    /// 模型提供商
    provider: Arc<dyn ModelProvider>,

    /// 模型路由器（可选，如果设置则使用路由功能）
    router: Option<ModelRouter>,

    /// 工具执行器
    executor: Arc<ToolExecutor>,

    /// 内容寻址附件仓库：图片卸载时落盘，`read_attachment` 按 id 取回
    attachment_store: sinocode_tools::attachment_store::AttachmentStore,

    /// 工具意图日志（差距一：可选的持久化意图 + 操作级工具记忆）。
    /// Some 时，每次工具执行前记录意图、完成后标记 Done；崩溃恢复时读取
    /// Pending 的写意图注入"中断标记"。None = 不启用（默认，零开销）。
    tool_intent_log: Option<crate::tool_intent_log::ToolIntentLog>,

    /// 上下文管理器
    context: ContextManager,

    /// 检查点回调（可选，用于在写操作前自动创建检查点）
    checkpoint_callback: Option<Arc<crate::checkpoint::CheckpointCallbackWrapper>>,

    /// 子代理管理器（可选，用于通过 Task 工具启动子代理）
    subagent_manager: Option<Arc<SubagentManager>>,

    /// MCP 客户端列表（可选，用于调用 MCP 服务器提供的工具）
    mcp_clients: Option<sinocode_tools::mcp::SharedMcpClients>,

    /// 上次观察到的 MCP 工具表变更代次总和（所有客户端求和）。
    ///
    /// 服务器推送 `notifications/tools/list_changed` 时客户端只记代次，
    /// 由 `poll_mcp_tool_changes` 在轮次边界比对并触发 `refresh_mcp_tools`。
    mcp_tool_generation: u64,

    /// 提示缓存（可选，用于缓存系统提示词前缀，减少重复传输）
    prompt_cache: Option<PromptCache>,

    /// 流式事件发送端
    event_tx: mpsc::Sender<AgentStreamEvent>,

    /// 流式事件接收端（外部消费者通过 subscribe 获取）
    /// 使用 Option 包装，subscribe 时 take 出来，后续调用返回 None
    event_rx: Option<mpsc::Receiver<AgentStreamEvent>>,

    /// 对话历史（维护完整的消息序列，用于发送给模型）
    messages: Vec<ChatMessage>,

    /// Think-only 递进提醒的瞬态载体：step_decide 写入，step_prompt 组装 Tier3
    /// 动态后缀时 take 消费。不写历史、不进稳定前缀，避免逐轮重算缓存。
    pending_think_only_nudge: Option<String>,

    /// 行为守卫提示（重复工具 / 只读打转 / 低产出 / 首次落笔停滞）的**一次性**
    /// 载体：守卫写入，step_prompt 组装 Tier3 动态后缀时 drain 消费，只投递一轮。
    ///
    /// 2026-12-09 会话实证（09:17–09:22）：四条守卫都把提示 `push` 进 `messages`
    /// 永久留在历史里。模型每轮重读到「你已连续多次只读…始终没有实际文件改动」
    /// 这类**当时为真、此刻已过期**的断言，就先用整轮回复"系统提醒是陈旧的"
    /// 再说别的——同一句复读 25 次。守卫提示是信号不是史料：只在触发那一轮
    /// 可见，随后立即消失，模型没有可复读的对象，历史也保持字节稳定。
    pending_guard_nudges: Vec<String>,

    /// 本次 run 已投递过的守卫提示指纹（文本内数字归一后的哈希）。
    ///
    /// 同一族提示（如「同一目标只读 N 次」）在一次 run 里只投递一次：阈值触发
    /// 后计数继续累积，若不去重就会每隔几轮复读一遍。数字归一让「已连续 612 秒
    /// 18 轮」与「已连续 1204 秒 30 轮」视作同一条，避免换皮复读。
    guard_nudges_emitted: std::collections::HashSet<u64>,

    /// 已真正投递给模型的守卫提示条数（诊断/回归用）。
    ///
    /// 守卫提示不落历史，测试无法再从 `messages` 里找它；这个计数在同一条
    /// 生产路径（step_prompt drain）上累加，既能证明「接线发生了」，又不会
    /// 把一次性提示变成可复读的史料。
    guard_nudges_delivered: usize,

    /// 最近一条已投递的守卫提示原文（诊断用；不参与提示词组装）。
    last_delivered_guard_nudge: Option<String>,

    /// 本次引擎装配时是否**从外部带入**了压缩摘要（上下文快照 / 历史信封）。
    ///
    /// 与 `context.compacted_summary.is_some()` 语义不同：后者在「本引擎自己
    /// 压缩过」后也为真。REPL 复用同一个 `AgentLoop` 跑多个任务，若用后者当
    /// 判据，第一次压缩之后 `clear_compaction_state()` 就再也不会执行，
    /// 跨任务隔离（R28）失效——旧任务的摘要会被新任务误用。
    ///
    /// 本标记只在 `set_messages`（历史回填）与 `restore_from_context_snapshot`
    /// （快照恢复）里置位，即「引擎启动时外部给的」，任务入口据此决定
    /// 「保留摘要 + 重置闸门」还是「彻底清空」。
    compaction_summary_carried: bool,

    /// 与外部共享的实时历史镜像（可选）。
    ///
    /// 由 GUI/CLI 通过 `install_messages_mirror()` 安装。每轮构建 Prompt 前
    /// 以非阻塞方式把 `messages` 同步进去，使宿主在 `abort()`（用户插话/停止）
    /// 或进程异常退出时，仍能取到**本轮已产生的工具调用与结果**，
    /// 而不是回退到「本轮开始前」的旧历史。未安装时为 None，零开销。
    messages_mirror: Option<Arc<tokio::sync::RwLock<Vec<ChatMessage>>>>,

    /// 运行时条目树（P4：非活动分支 + 追加式 context_edit）。
    ///
    /// 活动路径就是 `messages` 的线性顺序；本结构只保存非活动分支与编辑。
    /// context_edit 投影在构建 provider 请求时应用
    /// （`project_context_edits`），`messages` 本身永远保存原始历史。
    /// 随 `SessionData.entry_tree` 持久化（`entry_tree()` / `set_entry_tree`）。
    entry_tree: crate::session_tree::RuntimeEntryTree,

    /// 任务事件 sink（可选，规划 M5「对外暴露」）。
    ///
    /// 宿主经 `install_task_event_sink()` 注入 `Arc<dyn TaskEventSink>`
    /// （典型实现 `task::TaskEventHost`：落盘 `SessionStore` + 推进本地
    /// `TaskGraphWatch`）。未注入时为 None：触发点静默跳过，行为与
    /// 未启用任务图完全一致（零开销）。
    task_event_sink: Option<Arc<dyn crate::task::TaskEventSink>>,

    /// 当前 run 的主任务 ID（由 sink 同步分配；收尾/失败事件指向它）。
    /// 每次 run 开始时重新分配，未注入 sink 时为 None。
    current_task_id: Option<String>,

    /// 最近一次「验证类命令」（cargo test/check/clippy、npm test 等）是否以
    /// 非 0 退出码结束。
    ///
    /// `run_command` 即使退出码非 0 也返回 `success = true`（退出码在结构化
    /// 契约的 `exit_code` 里），因此不能只看 `success`。Goal Gate 收尾时读
    /// 本标记：验证失败且此后没有成功的同类命令 → 拦截「已完成」总结。
    ///
    /// 刻意只记构建/测试/lint 命令，`rg` 无匹配返回 1 属正常语义，不参与。
    /// 仅内存态、不随会话持久化：恢复会话后最坏是少拦一次，不会误拦。
    last_verification_failed: bool,

    /// 宿主显式声明的确定性验收判据（P1：Goal Gate 验收器）。
    ///
    /// 只在启发式判定 `Completed` 后执行：模型即将被放行时才付命令执行成本；
    /// `Impossible` / `NeedsMoreWork` 的原 hint 不被覆盖。验收是确定性判据，
    /// 先于 LLM judge（`should_judge_stop`）生效。
    ///
    /// 权威来源是运行时字段，不是 `GoalCondition`：后者只能经
    /// `set_goal_condition` 搬运到这里，且无法从 `create_goal` 历史恢复。
    /// 仅内存态、不随会话持久化：恢复会话后不误拦，最多少拦一次。
    acceptance_spec: Option<crate::goal_evaluator::AcceptanceSpec>,

    /// 验收门禁专属防复读闩锁（12-09 bug 修复）。
    ///
    /// 刻意与 `strong_summary_gate_blocks` 分离：后者被 todo 未清零、中间进度等
    /// 启发式规则共用，验收若复用它，首次失败会被其它规则提前 arm 的闩锁误判为
    /// 「无新工作的复读」而静默放行，使确定性验收形同虚设。
    acceptance_gate_blocks: u32,
    acceptance_gate_tool_count: u64,

    /// 上一次成功 `todo_write` 的规范参数指纹，用于识别无变化的重复同步。
    last_todo_write_fingerprint: Option<String>,

    /// 最近一次已落盘的任务阶段名（缺口 1：阶段去重用）。
    ///
    /// `emit_state_change` 每轮迭代都会被调用多次，同一 phase 会反复出现；
    /// 每次 emit 都是一次 JSONL 追加 + fsync，不去重会让长任务的事件流膨胀。
    /// 只有 phase 真正变化时才发 `StateChanged`。
    last_emitted_task_phase: std::sync::Mutex<Option<String>>,

    /// 本轮用户消息附带的多模态图片 ((media_type, base64_data), ...)
    ///
    /// GUI 发送带图片的消息时，图片经 send_message 组装为多模态 user 消息后，
    /// 还需在 run()/run_single() 注入用户消息时一并附加，否则图片进不了 agent 上下文。
    /// 每次 run 消费后清空（一次性）。
    initial_images: Vec<(String, String)>,

    /// 可用工具定义列表（用于发送给模型）
    tools: Vec<ToolDefinition>,

    /// 上一次推理的文本内容（供决策步骤使用）
    last_inference_content: Option<String>,

    /// 上一次推理的工具调用列表（供决策步骤使用）
    last_inference_tool_calls: Option<Vec<ToolCall>>,

    /// 上一次推理的使用量（供决策步骤传递到事件）
    last_inference_usage: Option<sinocode_models::types::Usage>,

    /// 上一次推理使用的模型名称
    last_inference_model: Option<String>,

    /// 上一轮迭代使用的模型名称（v1.0.325：用于检测任务中途的模型切换并明确通知用户）
    last_iteration_model: Option<String>,

    /// 模型故障恢复：本轮（同一任务内）已尝试过的模型
    ///
    /// 存的是路由器 `api_model_name` 归一化后的裸名，
    /// 这样才能和运行时记录的当前模型直接比较。当模型长时间无正文输出或请求失败后，
    /// AI 会按「让AI自行选择」的顺序链往后切到尚未尝试的模型继续执行。
    model_recovery_tried: Vec<String>,

    /// 模型故障恢复：当前处于顺序链的第几轮（从 1 开始）
    ///
    /// 一整条链（含末尾的兜底模型）走完仍无可用模型时回到链首、轮次 +1；
    /// 达到 `MAX_MODEL_RECOVERY_ROUNDS`（3 轮）后停止任务并报无可用模型。
    model_recovery_round: u32,

    /// 模型超时恢复：触发恢复时使用的原始模型
    ///
    /// 用于在日志和通知中告知用户切换前使用的模型。
    model_recovery_original_model: Option<String>,

    /// 上一次推理的 finish_reason（供决策步骤分类使用）
    /// classifyAssistantStep：根据 finish_reason 和内容
    /// 判断是继续循环还是终止，避免 think-only/empty 响应被误判为最终回复
    last_finish_reason: Option<String>,

    /// 上一次推理是否产生了思考内容（thinking delta）
    ///
    /// 扩展思考模式下，模型可能只返回思考内容而无文本内容（think-only）。
    /// 此标志用于 `classify_assistant_step` 区分 ThinkOnly 和 Invalid：
    /// - 有思考内容 + 无文本内容 → ThinkOnly（注入续写提示）
    /// - 无思考内容 + 无文本内容 → Invalid（注入重试提示）
    last_inference_had_thinking: bool,
    /// 连续调用记录（用于检测停滞性的重复工具调用）
    /// 键：工具名；值：该工具最近调用的 (参数摘要, 参数) 元组，最多保留 5 条
    consecutive_tool_calls: std::collections::HashMap<String, Vec<(String, serde_json::Value)>>,

    /// 本轮推理累计的思考内容（v1.0.444 新增）。
    ///
    /// 用于把推理模型的 reasoning 随助手消息一起持久化，避免「space-bunny 等推理模型
    /// 在仅返回工具调用的轮次里，思考被整体丢失（只有工具调用、没有思考输出）」的问题。
    /// 当 delta 阶段与末尾 message 都没收到任何思考时为 None。
    last_inference_reasoning: Option<String>,

    /// 本轮推理的 thinking 块签名（Anthropic）。
    ///
    /// 与 `last_inference_reasoning` 一同写入助手消息；下一轮请求启用扩展思考时
    /// 随 thinking 块回放，否则 Anthropic 在多轮工具调用中会返回 400。
    last_inference_reasoning_signature: Option<String>,

    /// 上一次用户输入（供路由器使用）
    last_user_input: Option<String>,

    /// 本次用户输入是否已派发过 `UserPromptSubmit` Hook。
    ///
    /// `step_build_prompt` 在主循环每轮迭代都会重新构建提示词，若在那里无条件
    /// 派发，一次提交会按迭代次数重复触发 Hook（实测 1 次提交记 3 条日志）。
    /// 每一份新用户输入（含插话）只在首轮派发一次，赋值 `last_user_input` 时复位。
    user_prompt_hook_fired: bool,

    /// 当前任务目标（run/run_single 开始时捕获的真实用户任务，权威来源）。
    ///
    /// 上下文压缩后的强制续行提醒、进度摘要均以此为准，避免从消息历史中
    /// 误取 few-shot 示例或注入的项目上下文（如 SINOCODE.md）当作"原始任务目标"，
    /// 从而导致压缩后模型无端输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
    task_goal: String,

    /// 会话根目标：只在首条实质用户消息写入，情绪/元反馈不能覆盖。
    ///
    /// 运行时字段（不进会话快照）；GUI 每轮重建引擎时由 `run_turn` 从历史重新解析。
    root_goal: Option<String>,

    /// 扩展思考配置
    extended_thinking: ExtendedThinkingConfig,

    /// 长期记忆管理器（可选）
    memory: Option<MemoryManager>,

    /// 待审批的工具调用列表
    pending_tool_calls: Vec<ToolCall>,

    /// 被拒绝的工具调用 ID 集合（审批通过后，记录被拒绝的工具 ID）
    pending_rejected_ids: HashSet<String>,

    /// 已派发过 `PreToolUse` Hook 的工具调用：`tool_call.id → Hook 改写后的入参`。
    ///
    /// 沙箱 `Ask` 会把调用挂进 `pending_permission_denied`、转 `WaitingApproval`；
    /// 用户批准后 `step_execute` 会把**同一个** `ToolCall` 再跑一遍，于是
    /// `check_pre_tool_use` 被二次调用，Hook 命令被执行两次（实测 `--debug`
    /// 日志里单次工具调用出现两行「执行 Command Hook: PreToolUse」）。
    /// 按 `tool_call.id` 记账，同一调用只过一道门；重放时还原首次改写后的入参。
    pre_tool_use_checked: HashMap<String, serde_json::Value>,

    /// 执行器层面权限被拒的工具调用及原因（step_execute 中捕获的 PermissionDenied）
    ///
    /// 当工具在执行阶段返回 PermissionDenied 错误时，不直接反馈给模型，
    /// 而是保存到这里并触发 PermissionRequired 事件，让用户选择
    /// （拒绝/加入白名单/允许），用户选择后继续执行。
    pending_permission_denied: Vec<(ToolCall, String)>,

    /// step_execute 执行期间暂存失败上限系统提示，待补齐全部剩余 tool_result 后再注入，
    /// 避免 system 提示夹在 tool 消息中间破坏 assistant→tool 连续配对。
    defer_failure_limit_notice: bool,

    /// 本轮被沙箱判为「可询问」（Ask）的工具调用对应的沙箱操作请求
    ///
    /// 用户批准审批条后（`run_loop` 的 Approved / ApprovedWithPath / ApprovedAll
    /// 分支）据此向守卫回记**一次性**授权：执行器的 `approve_once` 只解执行器的门，
    /// 解不开沙箱门，不回记的话批准完下一轮照样再弹（v1.0.538 修的循环）。
    /// 用户拒绝或本轮未进入审批时清空，不留到以后自动生效。
    pending_sandbox_requests: Vec<(String, sinocode_sandbox::permission::OperationRequest)>,

    /// doom_loop 权限询问标记
    ///
    /// 当检测到连续相同工具调用达到阈值时（对标 MiMo-Code DOOM_LOOP_THRESHOLD），
    /// 设置此标记并弹出权限对话框，让用户决定是否继续。
    /// WaitingApproval 处理器根据此标记走不同的分支：
    /// - 批准：清空循环状态，继续执行工具
    /// - 拒绝：注入策略调整提示，回到 BuildingPrompt 重新决策
    pending_doom_loop: bool,

    /// 「本次允许」的授权守卫（对当前批次工具调用有效）
    ///
    /// R16-DEEP-041 的延续：修复 runtime_overrides 永不清理的安全问题。
    /// 当用户选择「允许」（Approved，非 ApprovedAll）或 doom_loop 批准时，
    /// 工具被加入 runtime_overrides 使 Executor 跳过权限检查。但此前
    /// 这些工具从未被移除，导致一次性批准变成会话级永久批准 ——
    /// 后续相同工具的调用将自动通过，不再弹出权限对话框，存在安全风险。
    ///
    /// 原方案是自维护 `temp_approved_tools: HashSet` 并在 step_execute 结束时
    /// 手工从 runtime_overrides 移除（还要靠 trusted_tools 检查避免误删）；
    /// 现在改用执行器的 RAII 守卫（与 TUI §9.10 同一份机制）：批准即
    /// `approve_once`，守卫存到这里，step_execute 结束 `clear()` 时 drop
    /// 撤销。守卫的 `added` 语义自带「不撤销既有授权」——比原先的
    /// 「remove 除非 trusted」更精确（启动时由 trusted_tools 同步进
    /// `runtime_overrides` 的名字不会被守卫误删）。命令级临时放行也由
    /// 同一个守卫承载（§9.10）。ApprovedAll 路径不走守卫（工具已进
    /// trusted_tools 持久化，用 `approve_for_session` 不撤销）。
    approval_grants: Vec<sinocode_tools::executor::ApprovalGrant>,

    /// 审批请求发送端（外部可通过此 channel 发送审批结果）
    approval_tx: Option<mpsc::Sender<ApprovalDecision>>,

    /// 审批结果接收端
    approval_rx: Option<mpsc::Receiver<ApprovalDecision>>,

    /// ask_user 用户输入发送端（外部可通过此 channel 发送用户回答）
    user_input_tx: Option<mpsc::Sender<String>>,

    /// ask_user 用户输入接收端
    user_input_rx: Option<mpsc::Receiver<String>>,

    /// 宿主共享的定时任务调度器（REPL 有，GUI/TUI 可为 None）。
    /// 模型侧 `schedule_*` 工具与宿主空闲泵必须指向同一个实例。
    scheduler: Option<crate::scheduler::SharedTaskScheduler>,

    /// 当前会话的 worktree 驻留状态（进入时记录原根与工作目录，退出时精确还原）。
    worktree: Option<worktree_tools::WorktreeSession>,

    /// 待处理的 ask_user 工具调用 ID（WaitingApproval 处理时使用）
    pending_user_input: Option<String>,

    /// 待结算的 `exit_plan_mode` 调用：(tool_call_id, 计划正文)。
    ///
    /// 计划模式下模型调用 `exit_plan_mode` 后进入 WaitingApproval，等待用户
    /// 「批准执行 / 继续规划」；批准才退出计划模式并把计划正文交回模型。
    pending_exit_plan: Option<(String, String)>,

    /// 当前 ask_user 的可选等待时长（对标 DSH timed 模式）。
    /// `None` 表示阻塞等用户；`Some` 表示超时后返回 pending 结果并继续。
    pending_user_input_timeout: Option<std::time::Duration>,

    /// 超时后仍可被用户回答的问题 id（对标 DSH `continued` 状态）。
    /// 迟到回答在每个迭代边界注入为 user 消息，让模型在同一会话内看到答案。
    pending_timed_question: Option<String>,

    /// 项目根目录（用于生成计划文件）
    project_root: PathBuf,

    /// 本 AgentLoop 已应用过的项目上下文签名（root + 文件签名）。
    ///
    /// Pi 的 `diffSystemPromptSections` 口径：内容未变时不再往 transcript
    /// 追加系统消息。CLI 的 AgentLoop 是长生命周期的，重复调用
    /// `set_project_root` 若不去重，`add_project_instructions` /
    /// `add_system_prompt` 会重复 append 并重复累加 budget；GUI 每条消息
    /// 新建 AgentLoop，此字段天然为 None，正常注入一次。
    /// 详见 `context::project_context_cache`。
    project_context_applied: Option<(PathBuf, u64)>,

    /// Plan Mode 下记录的计划步骤
    planned_steps: Vec<PlannedStep>,

    /// 最近一次生成的计划文件路径（项目相对路径，便于压缩后引用时省 token）
    plan_file_path: Option<String>,

    /// 流式规则引擎（TTSR：正则匹配流式输出，触发时中止+注入+重试）
    stream_rules: crate::stream_rules::StreamRuleEngine,

    /// 树形任务跟踪（持久化到 .sinocode/task_tree.md）
    task_tree: crate::task_tree::TaskTree,

    /// 停止提醒是否已注入（防止无限循环）
    stop_reminder_injected: bool,

    /// 本次 run 已注入多少次「完全相同工具调用」自纠偏提示。
    ///
    /// 对标 ZCode/DSH：重复调用先给模型自纠偏机会，但提示本身也要限次
    /// （[`heuristics::MAX_REPEAT_TOOL_ADVISORIES`]），否则会变成新的上下文噪音。
    /// 每次 `run_turn` 开始归零，与 `recent_tool_signatures` 的重置口径一致。
    repeat_tool_advisory_count: usize,

    /// 连续「整批占位」轮数（echo noop / noop 子代理等，见
    /// [`heuristics::is_placeholder_round`]）。任何含真实操作的批次归零。
    ///
    /// 达到 [`heuristics::PLACEHOLDER_FUSE_ROUNDS`] 后 step_decide 熔断：
    /// 拒绝执行占位调用，回执直接给出模型宣称要调用的工具名+参数说明
    /// （2026-12-26 17:55 会话：60 次占位 0 次真实调用，三层守卫全失效）。
    placeholder_round_streak: u64,

    /// v1.0.456：压缩摘要回显纠正是否已用过（每轮任务至多一次，防循环重试）。
    /// 实测 bug：任务收尾轮恰逢上下文折叠时，模型输入以刚注入的
    /// 「[历史消息摘要: …]」user 消息收尾，弱模型把摘要原文复述成"最终报告"，
    /// 用户看到的不是报告而是压缩摘要（Done.output 实证）。
    digest_echo_retry_used: bool,

    /// 当前用户轮次是否属于"宽泛可切分任务"（决定是否启用并行派发提醒，见 `run()`）
    ///
    /// 用户给出"全面细致地检查本项目"这类**单一但可切分**的宽泛任务时，仅靠系统提示词
    /// 并不足以让模型主动并行——实测模型仍会自己逐个文件顺序读。
    parallel_hint_applicable: bool,

    /// 已注入并行派发提醒的次数（上限 `PARALLEL_HINT_MAX`）
    parallel_hints_sent: u8,

    /// 自最近一次写操作以来累计的只读工具调用数（行为纠偏计数器）
    ///
    /// 达到 `PARALLEL_HINT_REINFORCE_READONLY_CALLS` 时补注入一次提醒并归零；
    /// 发生写操作或成功派发并行子代理后同样归零。
    readonly_calls_without_parallel: u32,

    /// 当前用户轮次是否已成功派发过并行子代理（派发成功即停止提醒）
    parallel_dispatched: bool,

    /// 本用户轮次内是否已观测到成功的写操作（`MUTATING_TOOL_NAMES`）。
    ///
    /// v1.0.389：作为 auto_review 的触发门槛。此前 auto_review 对任何最终回复
    /// （包括"你现在用的模型名是啥？"这类纯问答）都执行 3 个维度、作用域为整个
    /// 项目的只读审查子代理，导致模型答完一句话后仍长时间空转（实测 4 分 42 秒）。
    /// 只有本轮真正改过文件时，代码审查才有意义。
    task_mutation_observed: bool,

    /// 本轮是否已经用「只给方案/结论，下一步再改」形态拦截过一次收尾。
    ///
    /// 2026-12-05 13:18 会话实证：首轮 16 轮只读探索后，模型输出
    /// 「结论（未改动文件）… 决定立即修改（下一步执行）」就停下，任务没收尾。
    /// 规则 3.7 需要拦一次把它推回执行；只拦一次，避免模型反复写方案时死循环。
    plan_only_stop_blocked: bool,

    /// 会话创建时间（用于在系统提示词中注入稳定的日期信息）
    ///
    /// 对标 MiMo-Code 的 prompt cache 优化：使用会话创建时间而非每次推理的当前时间，
    /// 确保系统提示词在会话期间保持不变，提高 prompt cache 命中率。
    session_created_at: chrono::DateTime<chrono::Utc>,

    /// 本用户轮次的 Git 快照文本（动态后缀注入，非 git 仓库为 None）
    ///
    /// 每轮用户消息开始时重新采集一次；同一轮内的多次构建复用同一份文本，
    /// 既避免每轮重复执行 git 命令，也保持轮内的提示词稳定。
    git_snapshot: Option<String>,

    /// 本用户轮次是否已尝试采集 Git 快照（区分「未采集」与「采集结果为空」）
    git_snapshot_loaded: bool,

    /// 上一次注入 Tier3 的 checkpoint 重建上下文指纹（内容未变时不重复注入）。
    ///
    /// `memory_checkpoint` 的内容只在压缩时写入，若每轮都把同一份全文重新拼进
    /// 动态后缀，模型会反复把压缩前的旧进度摘要当成当前状态来"纠正"。
    /// 2026-12-09 21:20 会话实证：压缩写入的 checkpoint 说「Bug 2/Bug 3 尚未修改」，
    /// 而实际改动早已落地，模型随后在 ~70 个连续轮次里以
    /// “The checkpoint memory is stale — …” 复述同一件事。压缩本身已把同一份
    /// 摘要作为 trailing user 消息写进历史，因此系统提示只需在内容**变化后**
    /// 投递一次；每轮构建提示词用指纹比对去重。
    last_injected_checkpoint_fingerprint: Option<String>,

    /// 模型覆盖（可选，由前端模型选择器传入，优先于 provider.default_model）
    ///
    /// 用户在输入框选择模型后，此字段被设置为该模型名，
    /// 所有推理调用优先使用此模型而非 provider 的默认模型。
    override_model: Option<String>,

    /// 持久化记忆存储（可选，用于自动注入相关记忆到上下文）
    persistent_memory:
        Option<Arc<tokio::sync::RwLock<crate::persistent_memory::PersistentMemoryStore>>>,

    /// 插件按需 MCP 连接中枢（会话级共享，可选）
    ///
    /// 未注入时插件声明的 on-demand MCP 永不连接、工具 schema 也不进上下文；
    /// 注入后，模型成功加载插件技能（read_file skill://...）即懒连接对应服务器。
    on_demand_hub: Option<Arc<crate::on_demand_mcp::OnDemandMcpHub>>,

    /// 任务完成后自动把现成任务摘要沉淀为 Decision 记忆（config memory.auto_capture）
    memory_auto_capture: bool,

    /// 持久记忆检索注入的字符预算（config memory.recall_budget_chars）
    memory_recall_budget: usize,

    /// 本轮（自上一条用户消息起）是否实际执行过工具：用于区分任务与纯闲聊，
    /// 决定收尾时是否自动沉淀摘要。每轮用户消息开始时复位。
    turn_had_tool_call: bool,

    /// 本轮 Goal Gate 已因「强总结信号」拦截过几次（v1.0.478）。
    ///
    /// 背景：强总结门控（todo 不一致 / 用户编号覆盖率不足）拦截后，模型会**重发**
    /// 几乎相同的 `<summary-start>` 总结；若拦截条件依旧成立（如模型始终不更新
    /// todo 状态），会被反复拦截直到 `MAX_GOAL_REACT`(=12) 才强制放行——实测一次
    /// 会话输出了 10 份重复总结（用户反馈"总结很啰嗦、重复好几遍"）。
    /// 修复：同一轮内对强总结信号**最多拦截一次**（给模型一次机会同步 todo/补齐
    /// 编号），第二次起直接放行，杜绝重复产出。每轮用户消息开始时复位。
    strong_summary_gate_blocks: u32,

    /// 上一次 Goal Gate 拦截时的 `work_tool_call_count`（有效工作调用数）。
    ///
    /// 用于区分「模型反复复读同一份总结」与「模型做了新工作后再次收尾」：
    /// 只有拦截后仍无新**有效工作**调用时，才抑制再次拦截（v1.0.478 防复读）。
    /// 2026-10-23 实证：长用户轮次中一次性闩锁早已耗尽，模型在 todo 仍
    /// pending/in_progress 时输出总结被直接放行，发布任务未完成就结束。
    /// v1.0.579 口径修正：改用有效工作计数——todo_write / read_tool_result
    /// 等记账轮询调用不算新工作，否则续写提示教模型调 todo_write、模型照做
    /// 后闩锁被重开，拦截与应答互相喂养形成死循环（2026-11-16 21:02 实证）。
    strong_summary_gate_tool_count: u64,

    /// 上下文记忆 Checkpoint 管理器（可选，用于上下文压缩时保存/恢复关键信息）
    ///
    /// 与 `checkpoint_callback`（文件系统检查点，用于 rewind）不同，
    /// 此管理器负责 `.sinocode/checkpoint.md` 和 `.sinocode/MEMORY.md`，
    /// 在上下文压缩时生成摘要，在上下文重建时注入。
    memory_checkpoint: Option<crate::context::CheckpointManager>,

    /// 取消令牌：外部可调用 `cancel()` 触发优雅取消
    ///
    /// WaitingApproval 状态通过 `tokio::select!` 同时监听审批 channel 和此令牌，
    /// 避免在 `approval_rx.recv().await` 上无限阻塞导致无法响应取消请求。
    /// CancellationToken 内部使用 Arc，clone 共享同一取消状态。
    cancellation_token: tokio_util::sync::CancellationToken,

    /// 当前会话 ID（可选，用于 TurnCancelRegistry 注册）
    ///
    /// 设置后，`run` 方法会在主循环开始时
    /// 注册 turn 的取消令牌到进程级注册表，使外部 `stop_inference` 命令
    /// 无需获取 agent 锁即可通过 `cancel_session(session_id)` 触发即时取消。
    /// 未设置时（None），跳过注册，保持向后兼容。
    session_id: Option<String>,

    /// 缓存路由键（惰性生成，每实例稳定）：OpenAI `prompt_cache_key` /
    /// Anthropic `metadata.user_id`。同会话逐轮请求的前缀高度重合，稳定键
    /// 让 provider 把请求路由到同一缓存区，提升输入缓存命中率。
    /// 优先取 session_id；缺省按实例创建时间生成。
    cache_key: std::sync::OnceLock<String>,

    /// 已挂接后台看护的命令后台进程 ID 集合（防同一 id 重复 spawn 看护任务）。
    ///
    /// 每次 `maybe_spawn_background_watch` 为某个 `background_id` 启动看护任务时
    /// 将 id 记入；看护任务自行结束（进程完成 / 被兜底杀掉 / executor 已释放）无需
    /// 显式移除，此集合仅用于避免同一 id 在同一 agent 运行期内被重复 watch。
    watched_backgrounds: std::collections::HashSet<u64>,

    /// Goal Gate 的 LLM Judge 评估器（可选）
    ///
    /// 当 `AgentLoopConfig.goal_judge_model` 配置时创建。在 `goal_gate_check`
    /// 中，启发式规则返回 NeedsMoreWork 时，调用此评估器做独立 judge 评估。
    goal_evaluator: Option<GoalEvaluator>,

    /// 最近一次 Goal Judge 的逐条达成态（GoalUpdated 事件的数据源）。
    ///
    /// judge 只在配置了 judge 模型或收尾仲裁时运行；没跑过 judge 时保持空，
    /// 前端显示「未评估」而不是假勾选。宿主 `set_goal_condition` /
    /// `clear_goal_condition` 会重置它（新条件的旧达成态不可信）。
    last_goal_evaluations: Vec<crate::goal_evaluator::JudgeCriterionEval>,

    /// 本轮目标工具的权威来源（goal_lifecycle 权威检查）。
    ///
    /// `run_turn` 入口按用户消息是否为 goal-round 注入设置：真实用户输入 =
    /// DirectHuman；自动续轮 = GoalRound（生命周期管理动作被拒，终态声明合法）。
    /// 宿主命令走 `apply_host_goal_action`，不受本字段影响。
    pub(crate) goal_turn_authority: goal_lifecycle::GoalAuthority,

    /// 宿主注入的持久化目标快照（GUI/TUI 会话恢复携带真实 id/revision/续轮数）。
    /// 一次性：`ensure_goal_state_restored` 消费后清空；不覆盖已有显式目标。
    restored_goal_snapshot: Option<crate::goal_evaluator::GoalCondition>,

    /// 显式清除目标后禁止从旧 `create_goal` 历史恢复。
    ///
    /// 这是跨引擎重建/会话恢复的“清除墓碑”：`clear_goal_condition` 置位，
    /// 之后模型重新 `create_goal`（`set_goal_condition`）会解除；只存在内存，
    /// 跨进程由 `SessionData.goal_state = Cleared` 持久化。
    goal_restore_suppressed: bool,

    /// MCP 后台健康监控 watchdog 任务句柄
    ///
    /// 每次 `set_mcp_clients` / `set_mcp_clients_shared` 时重建。
    /// 旧句柄先 abort 再替换，避免重复 watchdog。
    mcp_watchdog_handles: Vec<tokio::task::JoinHandle<()>>,

    /// 异步工具（后台任务）登记表。
    ///
    /// 工具返回带 `async_pending` 标记的结果时在此登记，主循环继续推进；
    /// 后台任务完成时把同一条 tool_result 的内容就地回填。
    /// 详见 `crate::async_tool`。
    async_tools: crate::async_tool::AsyncToolRegistry,

    /// 待注入下一轮 prompt 的「后台任务完成提醒」。
    ///
    /// 后台任务完成时模型可能已经说完话或在做别的事，仅改写 tool_result
    /// 不足以让它注意到；这里攒一行提醒，由 `step_build_prompt` 统一注入。
    async_nudges: Vec<String>,

    /// 异步任务的内部进度回报通道（并行子代理「谁先完成谁先反馈」）。
    ///
    /// 子代理进度回调在后台任务里运行，拿不到 `&self`，故通过此通道把
    /// 「某个子代理完成了 + 结论首行」送回主循环，由 `poll_async_tools`
    /// 就地刷新对应 tool_result —— 模型不必等整批结束就能看到先完成的部分。
    async_progress_tx:
        Option<tokio::sync::mpsc::UnboundedSender<crate::async_tool::AsyncProgressMsg>>,
    async_progress_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<crate::async_tool::AsyncProgressMsg>>,

    /// 沙箱守卫（可选，单一拦截入口设计）
    ///
    /// `pre_tool` gate 模式：在 agent loop 的工具执行路径中
    /// 插入 `guard_operation` 调用，让 SandboxGuard 的危险命令检测、路径越界
    /// 检测、持久化审批规则、审计日志（含 action_tier / permission_request_id）
    /// 对 agent 自动调用的工具真正生效。
    ///
    /// 使用 `Arc<tokio::sync::RwLock<_>>` 包装，因为 `guard_operation` 需要
    /// `&mut self`，而 AgentLoop 在异步上下文中可能被多处引用。
    /// 关键：应与 AppState.sandbox_guard 共享 **同一个 Arc**，这样 GUI 在
    /// set_config/热重载中重建守卫后，运行中的 agent 通过同一把锁即时感知
    /// 最新的 network_enabled / strict_mode / allowed_paths，避免"设置已改、
    /// 正在跑的任务却仍用旧沙箱策略"的问题。
    /// 未注入时回退到 None，保持向后兼容（仅依赖 check_pre_tool_use +
    /// check_config_protection 的内置检查）。
    sandbox_guard: Option<Arc<tokio::sync::RwLock<SandboxGuard>>>,

    /// 锁定的工具快照
    ///
    /// 首次推理后将工具列表冻结为快照，后续 turn 一律返回此快照，
    /// 避免 MCP 工具异步注册或 watchdog 重连导致工具列表变化，
    /// 进而破坏 provider 的 prompt cache 前缀。
    ///
    /// 清空时机：会话切换、rewind、显式 mcp 管理工具调用、
    /// 以及一次性 MCP 后台注册补齐。
    locked_tools: Option<std::sync::Arc<Vec<ToolDefinition>>>,

    /// MCP 后台注册 race 的一次性 guard
    ///
    /// MCP 服务器在后台异步连接，首轮快照可能不含 `mcp__*` 工具。
    /// 此 guard 允许恰好一次重建以拾取后到的 MCP 工具（接受一次
    /// prompt-cache miss），之后 latch 为 true，防止"波浪式连接"的
    /// MCP 服务器反复 thrash 缓存。
    ///
    /// 重置为 false 的时机：显式 unlock_tools()（如 mcp reload）。
    mcp_late_register_resolved: bool,

    /// 缓存追踪器
    ///
    /// 追踪每次请求的消息前缀哈希，检测 provider prompt cache 是否被
    /// 意外破坏。当工具列表变化、rewind、会话切换时调用 reset()。
    cache_tracker: crate::cache_tracker::CacheTracker,

    /// 本轮工具结果指纹（B2）
    ///
    /// fingerprint(sha256 前 12 字节) → 首次出现的 tool_call_id。
    /// 同一推理轮内模型重复调用同一工具且结果字节一致时，后续结果
    /// 替换为一行去重标记，避免重复工具输出重复占用上下文与缓存前缀。
    /// 每轮推理循环开始时清空。
    turn_result_fingerprints: std::collections::HashMap<String, String>,

    /// 本轮已成功执行的只读工具调用（I4，对齐 Reasonix `tool_call_parse` duplicate blocking）
    ///
    /// key = "tool_name::<args JSON>"，value = 首次成功的 tool_call_id。
    /// 同一推理轮内模型以相同参数重复调用同一只读工具时，跳过重复执行，
    /// 直接复用首次结果，避免重复 IO 与上下文冗余。每轮推理循环开始时清空。
    turn_executed_calls: std::collections::HashMap<String, String>,

    /// 跨迭代「轮询去重」（v1.0.463）
    ///
    /// key = `read_tool_result` 的 `tool_call_id`，value = (上次返回内容的指纹, 已读取次数)。
    /// 与 `turn_result_fingerprints`（同轮、每轮清空）不同，本表**跨推理轮保留**：
    /// 模型在多个连续迭代里反复轮询同一个内容未变的结果时，后续轮次的结果被替换为
    /// 抑制提示，避免同一份文本反复占用上下文与缓存前缀。
    /// 内容一旦发生实质变化（任务完成 / 有新输出 / 翻到新页）即自动重置计数。
    poll_repeat_state: std::collections::HashMap<String, (String, u32)>,

    /// 上下文快照存储引用（可选，用于在 agent 运行期间保存 Ctx 数据）
    ///
    /// 外部通过此 Arc 引用，在 agent 运行期间定期更新 context_snapshot，
    /// 即使 agent 被消费后仍可通过此引用获取最新的上下文状态。
    context_snapshot_store:
        Option<Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>>,

    /// 上一次构建的系统消息三层结果，用于增量构建优化
    last_system_build: Option<(String, String, String)>,
    /// 上一次构建时的 Tier1 哈希，用于快速判断是否需要重建
    last_tier1_hash: u64,

    /// v1.0.440：上一次观测到的「延迟工具装载代数」
    ///
    /// 延迟工具（script / web_search / web_fetch / 会话历史 / 子代理 / 截断恢复）
    /// 平时不进模型可见清单，模型首次按名字调用时由 executor 当场装载进注册表。
    /// 装载会让 `registry.deferred_generation()` +1；本字段与之比对即可察觉
    /// 「工具清单变了」，进而把新工具补进 `self.tools` 并解锁快照。
    ///
    /// 这与 `mcp_late_register_resolved` 是同一类问题的两种来源，处理方式一致：
    /// 接受一次有意识的 prompt-cache miss，然后重新 latch 住不再变动。
    last_deferred_generation: u64,

    /// 语义级写工具重复失败熔断记录（D2，对齐 Reasonix `repeat_failure_guard`）
    ///
    /// key = 语义签名 `"{tool_name}\u{0}{path}\u{0}{old_strings}"`。区别于已有的
    /// 「归一化目标连续失败」（按文件路径粒度）与 `tool_cooldown`（按工具名粒度），
    /// 本记录针对 **同一条 old_string 锚点**（即使 new_string 变化仍算重复）统计
    /// 失败，因为 edit_file 反复失败的根因是 old_string 找不到，换 new_string 无用。
    /// 达到 `WRITE_FAILURE_FUSE_THRESHOLD` 后阻塞该锚点调用，并提示模型改策略；
    /// old_string_not_found/not_unique 类失败在阻塞前会复核文件当前状态，若锚点
    /// 已可重新匹配则放行并清空记录（对齐 `repeatFailurePreviewRechecksState`）。
    write_failure_records: std::collections::HashMap<String, WriteFailureRecord>,

    /// 写工具「重复成功」熔断计数，键为 `success_repeat_signature`（对齐 Reasonix
    /// `repeatSuccessCounts`）。同一写工具同参成功达到阈值后，在执行前阻塞。
    write_success_records: std::collections::HashMap<String, u8>,

    /// 本用户轮次内「失败后尚未补回」的文件改动尝试，键为归一化目标路径。
    ///
    /// 与 `write_failure_records` 的分工：后者按 old_string 锚点判重、达到阈值才
    /// **阻塞下一次同锚点调用**，且构造不出锚点签名（如模型发出空参数 `{}`）时
    /// 完全不登记；本账本只回答一个收尾问题——「这次改动到底落盘了没有」。
    /// 同目标写成功即清除；收尾时若仍非空且模型声称完成，Goal Gate 拦回循环。
    /// 参数推不出路径时退化为 `"{tool_name}\u{0}"` 键，保证空参数调用同样留痕。
    pending_failed_mutations: std::collections::HashMap<String, PendingFailedMutation>,

    /// 系统变更台账（运行时，见 `SystemMutation` 注释）
    system_mutations: Vec<SystemMutation>,
    system_mutation_seq: u64,
}

impl Drop for AgentLoop {
    fn drop(&mut self) {
        // 取消所有 MCP 健康 watchdog 后台任务，避免任务泄漏和 Arc 引用滞留
        for handle in self.mcp_watchdog_handles.drain(..) {
            handle.abort();
        }
    }
}

/// 沙箱守卫 `check_sandbox_guard` 拒绝结果的分类。
///
/// 区分"不可覆盖的硬性拒绝"与"权限不足但可询问用户"：
/// - `Hard`：破坏性命令、路径越界、黑名单等 → 调用方直接反馈失败结果，绝不弹窗。
/// - `Ask`：命令权限不足（白名单外、strict 模式未知命令）→ 汇入 `pending_permission_denied`，
///   触发用户三选一对话框（拒绝 / 本次允许 / 始终允许）。
#[derive(Debug)]
enum SandboxDenial {
    Hard(String),
    Ask(String),
}

impl std::fmt::Display for SandboxDenial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SandboxDenial::Hard(s) | SandboxDenial::Ask(s) => write!(f, "{}", s),
        }
    }
}

/// [`AgentLoop::finalize_tool_call`] 的处置结果——告诉调用方下一步怎么调度。
///
/// v1.0.422：把原先散落在串行 / 并行两个分支里的 `break` / `continue` 决策显式化，
/// 使后处理方法内部不需要知道自身被哪条路径调用（它因此不含「串行 / 并行」分支）。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum FinalizeOutcome {
    /// 正常完成，继续处理本层下一个工具调用。
    Continue,
    /// 执行期被权限/审批通道接管：已汇入 `pending_permission_denied`，
    /// **不产出 tool_result**（等用户决定后重新执行），调用方应 `continue`。
    PermissionDeferred,
    /// 连续工具失败已达上限，已注入系统消息，调用方应 `break` 终止本层。
    LimitReached,
    /// 工具声明执行后终止（`ToolExecutionResult::terminate`）：本批次剩余
    /// 工具调用不再执行，调用方应 `break`，控制权回到模型收尾。
    Terminate,
}

/// v1.0.437：判断一条权限拒绝原因是否属于「必须由用户授权、模型无法自救」。
///
/// 背景：全权（full）权限模式下，Agent 原本对**所有**权限拒绝一律静默处理成
/// 普通错误反馈给模型（不弹窗）。这对沙箱策略类拒绝是对的 —— 用户已授权一切，
/// 再问没有意义。但对**操作系统层面**的拒绝访问（文件 ACL、UAC 提升过的文件、
/// 其他用户拥有的目录）是错的：模型无论重试还是换工具都不可能成功，
/// 唯一出路是用户在系统层面给权限，或把该路径加入白名单。
///
/// 判据取自执行器 `file_io_error` 生成的固定文案（见该函数注释）——
/// 用结构化前缀而非模糊关键词匹配，避免把「路径不在允许范围内」这类
/// 沙箱策略拒绝误判成需用户授权。
fn requires_user_grant(reason: &str) -> bool {
    // 执行器在检测到 OS 拒绝访问时统一带上此前缀
    const OS_DENIED_MARKER: &str = "权限不足（系统拒绝访问）";
    if reason.contains(OS_DENIED_MARKER) {
        return true;
    }
    // 兜底：覆盖沙箱/路径解析层直接产出的原生英文/中文拒绝文案
    reason.contains("拒绝访问") || reason.contains("Access is denied")
}

/// 从待审批工具调用中提取命令文本（仅 run_command / bash 等命令工具）。
///
/// 用户在选择"本次允许/始终允许"时，把提取到的命令写入会话级或持久化放行集，
/// 使执行器白名单门（is_command_allowed）与沙箱审批规则均放行该命令。
fn extract_pending_command(tc: &ToolCall) -> Option<String> {
    let name = tc.function.name.as_str();
    if name != "run_command" && name != "bash" {
        return None;
    }
    let args: serde_json::Value =
        serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::Value::Null);
    args.get("command")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

// =============================================================================
// 单元测试
// =============================================================================

use heuristics::*;

pub mod ask_user_projection;
mod async_tools;
pub mod builder;
mod construct;
mod entry_tree;
mod failure_guard;
mod git_snapshot;
mod goal_gate;
pub mod goal_lifecycle;
mod goal_tools;
pub(crate) mod heuristics;
mod hooks_sandbox;
mod image_offload;
mod mcp_tools;
mod memory_accessors;
mod model_chain;
mod persistence_effort;
mod review;
mod run_loop;
mod run_single;
mod schedule_tools;
mod security_gate;
mod state_machine;
mod step_decide;
mod step_infer;
mod step_prompt;
mod stream_inference;
mod subagent_control;
mod task_completion;
#[cfg(test)]
mod tests;
mod tool_execution;
mod tool_recovery;
mod worktree_tools;
