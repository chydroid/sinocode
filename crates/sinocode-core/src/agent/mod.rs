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
use crate::session_log::{LogEntry, SessionLog, ToolCallSnapshot};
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
use sinocode_plugins::{load_extensions_from_dir, render_dynamic_resources, DynamicResource};
use sinocode_sandbox::error::SandboxError;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_sandbox::permission::{
    OperationRequest, OperationType, RiskLevel as SandboxRiskLevel,
};

// 沙箱预检结论类型：hooks_sandbox 是私有模块，经此处再导出给宿主（TUI 审批门
// match 它的变体）；实现见 `hooks_sandbox::check_sandbox_for_tool`。
pub use hooks_sandbox::SandboxVerdict;
use sinocode_tools::error::ToolError;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp::McpClient;
use sinocode_tools::partition::infer_dependencies;
use sinocode_tools::types::{PermissionPolicy, RiskLevel, ToolExecutionResult};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, trace, warn};

// =============================================================================
// JSON 修复辅助函数
// =============================================================================

/// 尝试修复截断的 JSON 字符串
///
/// 当流式响应中断或模型输出被截断时，JSON 参数可能不完整。
/// 此函数通过分析括号/引号配对来尝试补全缺失的闭合符。
///
/// # 示例
/// ```text
/// // 截断的 JSON: {"path": "/foo", "line": 1
/// // 修复后: {"path": "/foo", "line": 1}
/// ```
///
/// 该函数原为 `mod agent` 私有；子代理循环与 TUI 循环复用同一修复口径后
/// 提为 `pub`。其行为由 `mod tests::try_fix_truncated_json_*` 单测覆盖。
/// 此处用 `text` 避免每个 doctest 单独编译成 crate 触发 Windows
/// `ERROR_PIPE_BUSY`（Os code 231）。
pub fn try_fix_truncated_json(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 如果已经是有效的 JSON，直接返回
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return Some(trimmed.to_string());
    }

    // 双冒号笔误修复：模型偶发把 "key": 写成 "key"::（v1.0.506 会话实测，
    // deepseek 流式输出 read_file 参数时出现 "estimate"::）。只折叠紧跟在
    // 引号后的 `::`——字符串值内部的 ::（如 "a::b"）前面不是引号，不受影响；
    // 合法 JSON 在上方已提前返回，这里折叠后必须整体重解析成功才返回，
    // 失败则继续走下方的截断补全。纯 ASCII 替换，无字符边界问题。
    if trimmed.contains("\"::") {
        let collapsed = trimmed.replace("\"::", "\":");
        if serde_json::from_str::<serde_json::Value>(&collapsed).is_ok() {
            return Some(collapsed);
        }
    }

    // 尝试逐步修复：从后向前删除字符，直到找到有效 JSON
    // 这处理了 JSON 在任意位置被截断的情况。
    // 特别注意：必须逐字符（而非逐字节）回退。若工具调用参数含多字节 UTF-8
    // 字符（中文/emoji，如图片或路径、intent 字段），按字节回退会让 `end` 落在
    // 字符中间，`&trimmed[..end]` 直接 panic
    // （实测报错：start byte index 72 is not a char boundary; it is inside '范'）。
    let mut end = trimmed.len();
    loop {
        let candidate = &trimmed[..end];
        // 尝试补全闭合括号
        let fixed = complete_json_brackets(candidate);
        if serde_json::from_str::<serde_json::Value>(&fixed).is_ok() {
            return Some(fixed);
        }
        if end == 0 {
            break;
        }
        // 回退到前一个字符边界（跳过可能被截断的多字节字符）
        end = trimmed.floor_char_boundary(end - 1);
    }

    None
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

/// 根据括号配对补全 JSON 字符串
fn complete_json_brackets(input: &str) -> String {
    let mut result = input.to_string();
    let chars: Vec<char> = input.chars().collect();

    let mut brace_count: i32 = 0;
    let mut bracket_count: i32 = 0;
    let mut in_string = false;
    let mut escape_next = false;
    let mut string_char = ' ';

    for &ch in &chars {
        if escape_next {
            escape_next = false;
            continue;
        }
        if in_string {
            if ch == '\\' {
                escape_next = true;
                continue;
            }
            if ch == string_char {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_string = true;
                string_char = ch;
            }
            '{' => brace_count += 1,
            '}' => brace_count -= 1,
            '[' => bracket_count += 1,
            ']' => bracket_count -= 1,
            _ => {}
        }
    }

    // 补全缺失的引号
    if in_string {
        result.push(string_char);
    }

    // 补全缺失的右括号/大括号
    for _ in 0..bracket_count {
        result.push(']');
    }
    for _ in 0..brace_count {
        result.push('}');
    }

    // 移除末尾的逗号（无效 JSON）
    if result.ends_with(',') {
        result.truncate(result.len() - 1);
    }

    result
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
/// 完成的功能/模块、修改/新增的文件、测试验证、遇到的问题、遗留事项与结论。
/// 同时强调与上文保持一致但不重复堆砌，避免出现「重复提示 + 重复结论」。
const TASK_SUMMARY_INSTRUCTION: &str = "\
请立即输出规范 Markdown 总结：单独一行 `<summary-start>` 开头，正文以 `## 任务完成` 作标题，按分区列出（无内容的分区省略）：\n\
- **完成的功能/模块**：一行一类\n\
- **修改/新增的文件**：路径及改动要点\n\
- **测试与验证**：已验证的内容\n\
- **遇到的问题与解决**：无则省略\n\
- **遗留事项/后续建议**：全部完成则省略\n\
- **结论**：一句话最终状态\n\
最后单独一行 `</summary-end>`。\n\
**只输出这一份总结**：细节全部放进分区，块外不再写另一篇总结；与上文一致但不重复堆砌；结束语另起空行成段，不贴在最后一个列表项后。";

/// E2: 连续工具调用失败次数上限（Mistake Limits）
///
/// 对标 Cline v3.76 的 mistake limits。工具执行失败（success=false 或 Err）
/// 时递增 consecutive_tool_failures，成功时归零。超过此上限自动终止推理循环，
/// 避免模型反复尝试同一失败操作浪费 token。设为 5 次给予模型合理的试错空间。
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 5;

/// 上下文超限自动压缩重试次数上限（MAX_CONTEXT_LIMIT_RETRIES）
///
/// 当 provider 返回上下文超限错误时，自动触发压缩并重试推理。
/// 超过此上限后放弃重试，转为 Error 状态。
const MAX_CONTEXT_LIMIT_RETRIES: u32 = 5;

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
            Self::Persistent => "持久错误，请换一种方法",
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

    /// 工具执行完成（包含执行结果，用于前端显示工具结果卡片）
    ToolExecuted {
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
    crate::usage_accounting::record_usage(
        &format!("aux:{}", kind),
        model,
        provider_type.as_str(),
        u32::try_from(input).unwrap_or(u32::MAX),
        u.completion_tokens,
        u.cache_read_input_tokens,
        u.cache_creation_input_tokens,
        cost,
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
}

// =============================================================================
// Agent Loop 执行引擎
// =============================================================================

/// Agent Loop 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLoopConfig {
    /// 最大迭代次数（防止无限循环）
    pub max_iterations: usize,

    /// 每次推理的超时时间（秒）
    pub inference_timeout_secs: u64,

    /// 整个 Agent 运行的总超时时间（秒）
    ///
    /// 与 `inference_timeout_secs` 解耦：后者保护单次 LLM 调用，本字段保护整个
    /// agent.run() 的「静止窗口」。语义为**产出感知滚动超时**（默认 1800s）：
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
    #[serde(default)]
    pub permission_mode: String,

    /// 是否显示国际模型提供商（默认隐藏，国内无法直接访问）
    #[serde(default)]
    pub show_international_models: bool,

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
    /// 默认 180 秒，0 表示禁用（仅依赖 idle/总超时）。
    /// 中断后仅记日志、自动重试下一轮，不打扰用户；病态循环由上层护栏
    /// （自适应 nudge → 模型切换 → 全程无正文止损）接管并提示。
    #[serde(default = "default_thinking_only_timeout_secs")]
    pub thinking_only_timeout_secs: u64,

    /// 会话级无正文输出超时（秒）：整个 run 循环中若持续执行工具调用
    /// 但超过该时长未产出任何正文 Token（仅 thinking/工具调用），即强制
    /// 终止循环。
    ///
    /// 与 `thinking_only_timeout_secs`（单次流式推理内）互补：模型可能
    /// 陷入"思考→工具调用→再思考"的跨流循环，每个流都很短（以工具调用
    /// 结束），单流超时无法触发，导致循环直到总超时（1800s）才被中断，
    /// 期间前端被事件洪泛冻结、停止按钮无效。本字段在 run 循环层面兜底。
    /// 默认 180 秒（3 分钟），0 表示禁用（仅依赖总超时）。
    #[serde(default = "default_no_content_timeout_secs")]
    pub no_content_timeout_secs: u64,

    /// 连续无正文迭代上限：run 循环中连续多少次迭代（Inferring 步骤）
    /// 未产出正文 Token（仅思考/工具调用）即判定为"工具调用循环"并强制
    /// 终止循环。
    ///
    /// 与 `no_content_timeout_secs`（纯时间兜底）互补：模型陷入
    /// "思考→工具调用→再思考"循环时，每次迭代通常只有数秒~数十秒，
    /// 纯时间超时（180s）仍会让用户等待较久。按迭代计数可在更短时间
    /// 内识别循环（每次迭代都包含一次完整模型往返）。默认 8 次，
    /// 0 表示禁用（仅依赖时间超时）。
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
    /// 达到该值一半时先注入收敛提示（可恢复），达到该值硬停。
    /// 默认 16，0 表示禁用（仅依赖其余超时/循环检测）。
    #[serde(default = "default_max_low_output_iterations")]
    pub max_low_output_iterations: u64,

    /// 跨迭代"有效产出"墙钟超时（秒）：自上次「产出正文」或「工具确实成功推进」
    /// 起，若整个 run 循环超过该时长既无正文输出、也无任何有效工具产出，
    /// 即判定为"卡死黑洞"，强制触发模型恢复（切换备用模型），无可切换模型
    /// 时直接止损终止循环。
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

    /// 命令"空闲超时"（秒）：仅当连续 N 秒无任何输出且进程仍存活时才判定为
    /// "卡死/静默"，此时 run_command 自动转入后台执行（不硬杀）。默认 180，合法区间 60..=900。
    #[serde(default = "default_command_idle_timeout_secs")]
    pub command_idle_timeout_secs: u64,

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
}

/// `no_content_timeout_secs` 的默认值（供 serde 属性使用）
fn default_no_content_timeout_secs() -> u64 {
    180
}

/// v1.0.436 P1：从流式增量中提取思考内容（**两个并列来源**）。
///
/// 背景（2026-10-06 会话实证）：71 次推理中 56 次 `InferenceComplete.content`
/// 为空，而 `completion_tokens` 高达 677~1466 —— 模型明明输出了大量内容，
/// UI 却几乎看不到任何思考。根因是本函数原先只读 `delta.thinking`，
/// 而 DeepSeek 系模型（dots3-note-prev / space-bunny-alpha，经 Ecloud 等
/// 聚合平台）的推理内容走 `delta.reasoning_content`
/// （原始 JSON 的 `reasoning` 字段由 serde `alias` 并入），两者是**并列**字段，
/// 于是这类模型的思考被整体丢弃。
///
/// 优先级：`thinking` 优先（扩展思考模式的规范字段），缺失时回落
/// `reasoning_content`。两者皆无则返回 `None`（该增量不含思考）。
fn extract_stream_thinking(delta: &sinocode_models::types::DeltaMessage) -> Option<String> {
    match (delta.thinking.as_ref(), delta.reasoning_content.as_ref()) {
        (Some(t), _) => Some(t.clone()),
        (None, Some(r)) => Some(r.clone()),
        (None, None) => None,
    }
}

/// `max_consecutive_no_content_iterations` 的默认值（供 serde 属性使用）
fn default_max_consecutive_no_content_iterations() -> u64 {
    8
}

/// `max_low_output_iterations` 的默认值（供 serde 属性使用）
/// v1.0.352：从 16 提至 64，收敛提示在一半（32 轮）触发，
/// 给复杂任务足够探索时间。原 8 轮提示过于激进，频繁干预正常探索流程。
fn default_max_low_output_iterations() -> u64 {
    64
}

/// `no_content_wall_clock_timeout_secs` 的默认值（供 serde 属性使用）
fn default_no_content_wall_clock_timeout_secs() -> u64 {
    600
}

/// `thinking_only_timeout_secs` 的默认值（供 serde 属性使用）
///
/// v1.0.460：从 60 恢复为 180。60 是 v1.0.157 一次批量改动中误改的——GUI 设置页
/// 文案与输入框回退值、本文件多处注释均写「默认 180 秒」，三方不一致导致
/// 用户按 180 认知使用、运行时却按 60 生效：推理模型（如 glm-5.3-flash）在
/// 复杂任务上连续思考 60s 属正常产出，却被误判中断、丢弃全部思考进度后重来
/// （2026-10-12 18:23 实测会话两次触发）。180 仍受退化思考熔断 + 任务级
/// 自适应 nudge / 模型切换 / 全程无正文止损多层兜底保护。
fn default_thinking_only_timeout_secs() -> u64 {
    180
}

/// `stream_idle_timeout_secs` 的默认值（供 serde 属性使用）
///
/// 从 180 秒降低：先降到 30 秒，实测对强模型长考仍偏短易误触发，
/// 现定为 60 秒，在"快速检测连接问题"与"容忍 LLM 长考"间取得平衡
fn default_stream_idle_timeout_secs() -> u64 {
    60
}

/// `command_idle_timeout_secs` 的默认值函数（供 serde 属性使用）
fn default_command_idle_timeout_secs() -> u64 {
    180
}

/// `agent_timeout_secs` 的默认值函数（供 serde 属性使用）
fn default_agent_timeout_secs() -> u64 {
    1800
}

/// `goal_judge_before_stop` 的默认值函数（供 serde 属性使用）
fn default_goal_judge_before_stop() -> bool {
    true
}

/// 产出感知总超时触发后，自动「继续」续跑的最大次数（防真死时无限空转）。
const MAX_AUTO_CONTINUE_NUDGES: u32 = 1;

/// 是否为「等待/轮询类」工具。
///
/// 长编译、长批次子代理、后台命令运行期间，模型会反复调用这类工具等待结果。
/// 它们的重复调用属于正常推进，不是"病态工具调用循环"或"只读空转"，
/// 因此不应计入停滞判定（否则会把正常等待误判为模型异常并切换模型）。
fn is_wait_polling_tool(name: &str) -> bool {
    matches!(
        name,
        "read_tool_result" | "session_tool_result" | "check_command" | "kill_background_command"
    )
}

/// 生成工具调用的唯一签名（基于工具名和参数的哈希）
///
/// 用于区分"正常探索进展"（工具调用发生变化 → 重置无正文计数）与
/// "病态工具调用循环"（重复相同工具调用 → 递增计数）。
fn tool_calls_signature(tcs: &[ToolCall]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for tc in tcs {
        tc.function.name.hash(&mut hasher);
        tc.function.arguments.hash(&mut hasher);
    }
    format!("{:x}", hasher.finish())
}

/// 会实际改变工作区状态的工具名单。
///
/// "实质产出"判定（低产出空转守卫）与"只读重读打转"检测共用同一份名单，
/// 避免两处各写一份导致判定口径不一致。
/// v1.0.388：仅保留当前注册表中真实存在的写工具
/// （multi_edit/apply_patch/insert_at_line/create_directory 均已删除）。
const MUTATING_TOOL_NAMES: &[&str] = &["edit_file", "write_file", "delete_file", "move_file"];

/// v1.0.389：退化思考流熔断阈值——累计思考字符串长度下限。
///
/// 实测故障（9-25 08:03 会话）：模型思考流退化成重复垃圾（单个 turn 内 1247 条
/// "lock"/"locklock" 增量，共 1263 条 Thinking 事件）。此类流量让连接始终活跃，
/// idle 超时与 HTTP 超时都不触发，只能等 `thinking_only_timeout`（默认 180s）兜底，
/// 用户看到的是"答完一句就没完没了地思考"。
const DEGENERATE_THINKING_MIN_LEN: usize = 400;

/// v1.0.389：降级思考流判定——累计思考中出现过的不同字符数上限。
/// 达到 `DEGENERATE_THINKING_MIN_LEN` 长且不同字符不超过该值，即认为已退化。
const DEGENERATE_THINKING_MAX_DISTINCT_CHARS: usize = 6;

/// v1.0.389：降级思考流判定——同一思考增量连续重复次数上限。
const DEGENERATE_THINKING_MAX_REPEAT: usize = 60;

/// 单轮迭代"实质产出"的正文最小字符数。
///
/// 正文短于该值且未调用任何文件改动/任务规划工具，即视为一次"低产出轮"：
/// 模型只在做只读探索与重复推导，既没有向用户交付结论，也没有推进任何文件。
const LOW_OUTPUT_CONTENT_THRESHOLD: usize = 200;

/// `recent_tool_signatures` 的保留窗口长度。
///
/// 原为 10：模型读 40+ 个文件时，同一目标的重读签名会被其他文件的签名挤出
/// 窗口，"只读重读打转"检测永不触发（实测 66 次 read_file_lines 全程零告警）。
/// 扩大到 24 后，同一目标在窗口内被重读达到 `READ_ONLY_CHURN_THRESHOLD` 次
/// 即可被识别。
const RECENT_TOOL_SIGNATURE_WINDOW: usize = 24;

/// 只读重读打转阈值：自最近一次文件改动以来，同一【只读目标】被重复只读
/// 达到该次数即注入收敛提示。
///
/// 取 6（而非 4）以避开"合法分块读取大文件"（同一文件按不同行范围读 4~5 段）；
/// 真实打转场景远高于此（实测同一文件被重读 6 次以上）。
const READ_ONLY_CHURN_THRESHOLD: usize = 6;

/// 宽泛任务开头"并行派发提醒"的强注入轮数（前 N 轮每轮都注入）。
///
/// 取 3：足够覆盖模型从"开始读文件"到"意识到该并行"的窗口。
const PARALLEL_HINT_EARLY_ROUNDS: u32 = 3;

/// 行为纠偏阈值：未派发并行子代理前，累计只读工具调用达到该次数即补注入一次提醒。
///
/// 只靠开头几轮的提醒不够——实测模型常先 list_directory/todo_write，
/// 头几轮一过就退化成"自己一个文件一个文件顺序读"（9-18 14:15 会话实锤）。
/// 因此在模型已大量只读探索却仍未派发并行子代理时按调用量补提醒；
/// 发生写操作（`MUTATING_TOOL_NAMES`）或成功派发并行子代理后计数归零。
const PARALLEL_HINT_REINFORCE_READONLY_CALLS: u32 = 8;

/// 宽泛任务全程注入并行派发提醒的次数上限，避免在任务确实不可切分时持续打扰。
const PARALLEL_HINT_MAX: u8 = 8;

/// 宽泛任务开头注入的并行派发强提醒（v1.0.331）。
///
/// 只出现在 `step_build_prompt` 的 dynamic_parts 中，逐轮重建不累积；
/// 模型成功派发并行子代理后立即停止注入。
const PARALLEL_SUBAGENT_HINT: &str = "【并行派发提醒】这是可切分的宽泛任务：按目录/模块/关注点切成互不重叠区域，\
一次调用 run_subagents_parallel 并行派发（建议 3；单批上限等于当前并发度，默认 4、随推理档位可至 8/12，\
超出会自动分批，不必自己拆多次；\
只读用 explore，边查边改用 general），\
再由你汇总、补漏、统一验证。禁止自己逐个文件顺序读全项目。\
【补位规则】一批跑完若仍有空闲槽位，可立即再派下一批；\
每个任务完成即独立可用，需要某任务的完整结论时用 read_tool_result 按任务 id 取回。";

/// 判断本轮是否需要向提示词注入"并行派发提醒"（纯函数，便于单元测试）。
///
/// 触发条件（满足其一，且尚未成功派发、未达注入上限）：
/// - 任务开头前 [`PARALLEL_HINT_EARLY_ROUNDS`] 轮（iteration 为 0 基）；
/// - 自最近一次写操作以来累计只读调用已达 [`PARALLEL_HINT_REINFORCE_READONLY_CALLS`]。
fn should_inject_parallel_hint(
    applicable: bool,
    dispatched: bool,
    iteration: usize,
    readonly_calls: u32,
    hints_sent: u8,
) -> bool {
    applicable
        && !dispatched
        && hints_sent < PARALLEL_HINT_MAX
        && (iteration < PARALLEL_HINT_EARLY_ROUNDS as usize
            || readonly_calls >= PARALLEL_HINT_REINFORCE_READONLY_CALLS)
}

/// 判断用户任务是否为"单一但可切分的宽泛任务"（纯函数，便于单元测试）。
///
/// 这类任务（全面检查/审查/排查/审计整个项目…）天然可按区域拆成多个互不重叠的子任务
/// 并行执行，但措辞上只有"一件事"，模型容易退化成自己逐个文件顺序读。
/// 判定需要同时命中"范围词"与"动作词"，避免把单文件小改动也误判成宽泛任务。
/// 并行子代理批次的**后台任务体**（v1.0.446）
///
/// 一批子代理的任务图上下文（A2 接线：子任务树 + 依赖）。
///
/// `ids[i]` / `deps[i]` 与提交顺序对齐；`deps[i]` 是**同批内**的 0-based 下标。
/// 由 `AgentLoop::spawn_subagent_task_nodes` 构造，交给后台批次函数分波执行。
pub(super) struct SubagentTaskNodes {
    sink: std::sync::Arc<dyn crate::task::TaskEventSink>,
    ids: Vec<Option<String>>,
    deps: Vec<Vec<usize>>,
}

impl SubagentTaskNodes {
    /// 推进某个子任务的状态（`id` 缺失时静默跳过）。
    fn emit_state(&self, idx: usize, state: crate::task::TaskState) {
        let Some(Some(id)) = self.ids.get(idx) else {
            return;
        };
        let _ = self.sink.emit_event(
            id,
            &crate::task::TaskEvent::StateChanged { state, phase: None },
        );
    }

    /// 子任务收口（`completed` / `failed`）。
    fn emit_outcome(&self, idx: usize, outcome: crate::task::TaskOutcome) {
        let Some(Some(id)) = self.ids.get(idx) else {
            return;
        };
        let _ = self
            .sink
            .emit_event(id, &crate::task::TaskEvent::Outcome { outcome });
    }
}

/// 构造一个「未产出」的子代理结果（依赖失败/整波失败等占位用）。
///
/// 不复用 `SubagentManager::make_failed_subagent`：它是 `subagent` 模块私有，
/// 跨模块不可见；这里只需字段齐全，供聚合文本与结果列表使用。
fn failed_subagent_result(name: String, err: String) -> crate::subagent::SubagentResult {
    crate::subagent::SubagentResult {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        agent_type: crate::subagent::SubagentType::General,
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

/// 由 `AgentLoop::execute_subagents_parallel_tool` 登记为异步工具任务，
/// 在后台跑完整批子代理，产出聚合文本与 token 明细，交回主循环回填。
///
/// 刻意写成自由函数（不持有 `&self`）：tokio 任务要求 `'static`，
/// 借用 AgentLoop 会把整条主循环拖进后台任务的生命周期。
async fn collect_subagent_batch(
    manager: std::sync::Arc<crate::subagent::SubagentManager>,
    router: Option<ModelRouter>,
    configs: Vec<(crate::subagent::SubagentConfig, String)>,
    descriptions: Vec<String>,
    nodes: Option<SubagentTaskNodes>,
) -> crate::async_tool::AsyncToolOutcome {
    let started = std::time::Instant::now();
    let Some(nodes) = nodes else {
        // 任务图未接线：保持历史行为（整批一次并行）。
        return match manager.execute_parallel_with_router(configs, router).await {
            Ok(results) => {
                let (text, input, output) =
                    AgentLoop::build_subagent_batch_text(&results, &descriptions);
                crate::async_tool::AsyncToolOutcome::success(text)
                    .with_elapsed_ms(started.elapsed().as_millis() as u64)
                    .with_tokens(input, output)
            }
            Err(e) => {
                crate::async_tool::AsyncToolOutcome::failure(format!("并行子代理执行错误: {}", e))
                    .with_elapsed_ms(started.elapsed().as_millis() as u64)
            }
        };
    };

    // A2：按 `depends_on` 分波执行。同一波内的子任务互不依赖，一起并行；
    // 波的边界由「依赖是否全部完成」决定。这样任务图上的子任务不再是
    // 「全部同时 Running」，而是真实反映「谁在等谁」。
    let total = configs.len();
    let mut pending: Vec<Option<(crate::subagent::SubagentConfig, String)>> =
        configs.into_iter().map(Some).collect();
    let mut results: Vec<Option<crate::subagent::SubagentResult>> = vec![None; total];
    let mut finished = vec![false; total];
    let mut failed = vec![false; total];
    let mut last_error: Option<String> = None;
    let mut remaining = total;
    // v1.0.507：跨波总预算。每波各自享有 SUBAGENT_BATCH_WALL_SECS，波数一多就会
    // 线性叠加（N × 1200s），顶穿异步工具等待上限（SUBAGENT_BATCH_MAX_WAIT_SECS）：
    // 到点后批次结果不再回填、聚合整批丢失，任务图节点也永远停在 Running。
    // 这里改为整批共享一个截止时刻，耗尽即把剩余任务显式收口。
    let batch_deadline = std::time::Instant::now()
        + std::time::Duration::from_secs(crate::subagent::SUBAGENT_BATCH_WALL_SECS);
    // 进度口径：分母是整批任务数，起点接续前序波次（避免 3/3 → 1/2 回退）
    let mut progress_offset = 0usize;

    while remaining > 0 {
        // 就绪集：自身未完成且依赖已全部结束（完成或失败）
        let mut ready: Vec<usize> = Vec::new();
        for idx in 0..total {
            if finished[idx] {
                continue;
            }
            if nodes.deps[idx].iter().all(|d| finished[*d]) {
                ready.push(idx);
            }
        }
        if ready.is_empty() {
            // 依赖成环（或自相依赖）：剩下的任务无法被调度，显式收口为失败，
            // 不能留僵尸节点——这与「任何退出都产出终态」的不变式一致。
            for idx in 0..total {
                if !finished[idx] {
                    nodes.emit_outcome(idx, crate::task::TaskOutcome::failed("依赖成环，无法调度"));
                    finished[idx] = true;
                    failed[idx] = true;
                    // 循环随即 break，无需再维护 remaining
                }
            }
            break;
        }

        // 依赖失败的子任务不再执行（AllSettled 下也只跳过下游，不连坐无关任务）
        let (skipped, runnable): (Vec<usize>, Vec<usize>) = ready
            .into_iter()
            .partition(|idx| nodes.deps[*idx].iter().any(|d| failed[*d]));
        for idx in skipped {
            nodes.emit_outcome(
                idx,
                crate::task::TaskOutcome::failed("依赖任务失败，已跳过"),
            );
            results[idx] = Some(failed_subagent_result(
                descriptions.get(idx).cloned().unwrap_or_default(),
                "依赖任务失败，已跳过".to_string(),
            ));
            finished[idx] = true;
            failed[idx] = true;
            remaining -= 1;
        }
        if runnable.is_empty() {
            continue;
        }

        // v1.0.507：整批预算耗尽后不再启动新波。所有未完成任务显式收口为失败，
        // 保证「任何退出都产出终态」，也不给下一次波次留下空跑循环。
        if std::time::Instant::now() >= batch_deadline {
            let msg = format!(
                "子代理整批总预算（{}s）已耗尽，未能启动该任务；已完成子代理的结果已保留",
                crate::subagent::SUBAGENT_BATCH_WALL_SECS
            );
            last_error = Some(msg.clone());
            for idx in 0..total {
                if finished[idx] {
                    continue;
                }
                nodes.emit_outcome(idx, crate::task::TaskOutcome::failed(msg.clone()));
                results[idx] = Some(failed_subagent_result(
                    descriptions.get(idx).cloned().unwrap_or_default(),
                    msg.clone(),
                ));
                finished[idx] = true;
                failed[idx] = true;
            }
            break;
        }

        // 本波开始执行：Waiting → Running（无依赖者初始就是 Running，同态重入合法）
        for idx in &runnable {
            nodes.emit_state(
                *idx,
                crate::task::TaskState::Running {
                    phase: "running".to_string(),
                },
            );
        }

        let mut wave: Vec<(crate::subagent::SubagentConfig, String)> = Vec::new();
        for idx in &runnable {
            if let Some(pair) = pending[*idx].take() {
                wave.push(pair);
            }
        }

        let scope = crate::subagent::ParallelBatchScope {
            deadline: Some(batch_deadline),
            progress_offset,
            progress_total: total,
        };
        match manager
            .execute_parallel_with_router_scoped(wave, router.clone(), scope)
            .await
        {
            Ok(wave_results) => {
                // v1.0.507：缺失槽位必须合成失败并正常收口。旧实现 `continue`
                // 不推进 finished/remaining —— 下一轮 ready 仍含该 idx，但 pending
                // 已被 take 走，wave 为空 → 空任务立即返回 → 无限空转、节点永挂 Running。
                if wave_results.len() < runnable.len() {
                    warn!(
                        "并行波次结果不完整：期望 {} 个，实际 {} 个；缺失槽位按失败收口",
                        runnable.len(),
                        wave_results.len()
                    );
                }
                for (slot, idx) in runnable.iter().enumerate() {
                    let result = match wave_results.get(slot) {
                        Some(result) => result.clone(),
                        None => failed_subagent_result(
                            descriptions.get(*idx).cloned().unwrap_or_default(),
                            "子代理批次未返回该任务结果（批次提前结束），已按失败收口".to_string(),
                        ),
                    };
                    if result.success {
                        nodes.emit_outcome(*idx, crate::task::TaskOutcome::completed());
                    } else {
                        nodes.emit_outcome(
                            *idx,
                            crate::task::TaskOutcome::failed(
                                result
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "子代理失败".to_string()),
                            ),
                        );
                        failed[*idx] = true;
                    }
                    results[*idx] = Some(result);
                    finished[*idx] = true;
                    remaining -= 1;
                }
                progress_offset += runnable.len();
            }
            Err(e) => {
                // 整波执行失败：本波全部收口为失败，下游在下一轮被跳过。
                let msg = format!("并行子代理执行错误: {}", e);
                last_error = Some(msg.clone());
                for idx in &runnable {
                    nodes.emit_outcome(*idx, crate::task::TaskOutcome::failed(msg.clone()));
                    results[*idx] = Some(failed_subagent_result(
                        descriptions.get(*idx).cloned().unwrap_or_default(),
                        msg.clone(),
                    ));
                    finished[*idx] = true;
                    failed[*idx] = true;
                    remaining -= 1;
                }
            }
        }
    }

    let collected: Vec<crate::subagent::SubagentResult> = results
        .into_iter()
        .enumerate()
        .map(|(idx, r)| {
            r.unwrap_or_else(|| {
                failed_subagent_result(
                    descriptions.get(idx).cloned().unwrap_or_default(),
                    "未执行".to_string(),
                )
            })
        })
        .collect();

    if collected.iter().all(|r| !r.success) {
        if let Some(err) = last_error {
            return crate::async_tool::AsyncToolOutcome::failure(err)
                .with_elapsed_ms(started.elapsed().as_millis() as u64);
        }
    }
    let (text, input, output) = AgentLoop::build_subagent_batch_text(&collected, &descriptions);
    crate::async_tool::AsyncToolOutcome::success(text)
        .with_elapsed_ms(started.elapsed().as_millis() as u64)
        .with_tokens(input, output)
}

/// 解析 `tasks[i].depends_on` 为**同批内 0-based 下标**（纯函数）。
///
/// 契约：`depends_on` 是数组，元素为**同批任务的 1-based 序号**（`1` = 第一个
/// 子任务），也容忍字符串形式（`"1"`）。越界、自依赖、非数字一律忽略——
/// 派发不该因为一个写错的依赖号而整体失败。
fn parse_depends_on_indices(task: &serde_json::Value, idx: usize, total: usize) -> Vec<usize> {
    let Some(items) = task.get("depends_on").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out: Vec<usize> = Vec::new();
    for item in items {
        let raw = if let Some(n) = item.as_u64() {
            Some(n as usize)
        } else if let Some(s) = item.as_str() {
            s.trim().parse::<usize>().ok()
        } else {
            None
        };
        let Some(no) = raw else { continue };
        if no == 0 || no > total {
            continue;
        }
        let dep = no - 1;
        if dep != idx && !out.contains(&dep) {
            out.push(dep);
        }
    }
    out
}

fn is_broad_decomposable_task(user_message: &str) -> bool {
    /// 范围词：表明任务覆盖整个项目/多个模块，而非单个文件
    const SCOPE_WORDS: &[&str] = &[
        "全面",
        "整体",
        "全项目",
        "本项目",
        "这个项目",
        "该项目",
        "整个项目",
        "项目代码",
        "代码库",
        "所有模块",
        "全部模块",
        "各个模块",
        "各模块",
        "全量",
        "整个代码库",
        "全代码库",
        "整个仓库",
        "全仓",
        "通读",
        "逐个模块",
        "所有文件",
        "全部文件",
    ];
    /// 动作词：表明要做检查/分析类工作，而非单点修改
    const ACTION_WORDS: &[&str] = &[
        "检查", "审查", "排查", "审计", "巡检", "体检", "梳理", "重构", "review", "audit",
    ];

    let msg = user_message.to_lowercase();
    SCOPE_WORDS.iter().any(|w| msg.contains(w)) && ACTION_WORDS.iter().any(|w| msg.contains(w))
}

/// 判断单轮迭代是否属于"只读空转轮"（纯函数，便于单元测试）。
///
/// 只读空转 = 本轮至少发起了一次工具调用，且这些调用**全部**是只读工具
/// （不含任何会改动工作区的工具与任务清单工具），同时向用户输出的正文
/// 短于 [`LOW_OUTPUT_CONTENT_THRESHOLD`]。
///
/// - `tools`：本轮全部工具调用，元素为 `(工具名, 是否只读工具)`。
/// - `content_chars`：本轮正文（trim 后）字符数。
///
/// 纯思考轮（无工具调用）不在此计数：那属于 `max_consecutive_no_content_iterations`
/// 的职责，避免同一现象被两条守卫重复处罚。
fn is_low_output_iteration(tools: &[(&str, bool)], content_chars: usize) -> bool {
    if tools.is_empty() {
        return false;
    }
    let has_mutation = tools.iter().any(|(n, _)| MUTATING_TOOL_NAMES.contains(n));
    let has_todo = tools.iter().any(|(n, _)| *n == "todo_write");
    let all_readonly = tools.iter().all(|(_, readonly)| *readonly);
    !has_mutation && !has_todo && all_readonly && content_chars < LOW_OUTPUT_CONTENT_THRESHOLD
}

/// 从"最近工具签名"窗口中找出只读重读打转的目标（纯函数，便于单元测试）。
///
/// 计数口径：自最近一次文件改动工具出现以来，同一【只读目标】（签名中 `:` 之后的
/// 部分，通常是 file_path/command）被重复只读的次数；一旦出现
/// [`MUTATING_TOOL_NAMES`] 中的工具即清零重算——只惩罚"自最近一次改动之后的重复
/// 只读"，既不放过打转，也不会把"改一点、读一点"的正常交替误判成打转。
///
/// - `signatures`：按时间先后排列的工具签名。
/// - `is_readonly`：判定工具名是否为只读工具的谓词（调用方传
///   `AgentLoop::is_readonly_tool`）。
///
/// 返回首个达到 [`READ_ONLY_CHURN_THRESHOLD`] 的目标及其次数。
/// 去掉工具身份键末尾的区分参数指纹段。
///
/// 身份键由 [`sinocode_tools::executor::normalize_tool_identity`] 产出，格式为
/// `<tool>:<归一化目标>[:<16位hex指纹>]`。归一化目标自身可能含冒号（Windows
/// 盘符，如 `e:/a.rs`），因此指纹只能从右端按"恰好 16 位 ASCII hex"识别，
/// 不能按冒号切割取值；无指纹段时原样返回。
fn identity_without_fingerprint(sig: &str) -> &str {
    match sig.rsplit_once(':') {
        Some((prefix, suffix))
            if suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            prefix
        }
        _ => sig,
    }
}

fn find_readonly_churn(
    signatures: &[String],
    is_readonly: impl Fn(&str) -> bool,
) -> Option<(String, usize)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in signatures {
        if let Some(pos) = s.find(':') {
            let (name, rest) = (&s[..pos], &s[pos + 1..]);
            // 剥掉区分参数指纹：读同一文件的不同区段（offset/limit 不同）必须
            // 聚合到同一目标，否则翻页阅读会彻底绕过 churn 检测。
            let target = identity_without_fingerprint(rest);
            if MUTATING_TOOL_NAMES.contains(&name) {
                counts.clear();
            } else if !target.is_empty() && is_readonly(name) {
                *counts.entry(target).or_insert(0) += 1;
            }
        }
    }
    counts
        .iter()
        .find(|(_, c)| **c >= READ_ONLY_CHURN_THRESHOLD)
        .map(|(target, cnt)| (target.to_string(), *cnt))
}

/// 自适应推进守护的"是否触发 nudge"决策（纯函数，便于单元测试）。
///
/// 对齐 Reasonix `storm_breaker.go` 的 `todoProgressNudge` 设计：硬停前先在
/// 阈值一半的自适应检查点注入一条保持 turn 存活的进度检查提示。
///
/// 返回 `Some(阈值)` 表示应当触发 nudge（该值用于文案中提示"已连续多少轮"），
/// `None` 表示不应触发（阈值过小/已 nudge 过/非病态）。
///
/// - `is_pathological`：本轮是否为病态循环（重复相同工具调用或纯思考）。
/// - `consecutive`：已连续的无正文迭代计数。
/// - `max_consecutive`：硬停阈值。
/// - `nudge_done`：本推进周期是否已触发过 nudge。
fn adaptive_stall_nudge_should_fire(
    is_pathological: bool,
    consecutive: u64,
    max_consecutive: u64,
    nudge_done: bool,
) -> Option<u64> {
    if !is_pathological || nudge_done || max_consecutive < 2 {
        return None;
    }
    let at = (max_consecutive / 2).max(1);
    if consecutive >= at {
        Some(at)
    } else {
        None
    }
}

impl AgentLoop {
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
            no_content_timeout_secs: default_no_content_timeout_secs(),
            max_consecutive_no_content_iterations: default_max_consecutive_no_content_iterations(),
            max_low_output_iterations: default_max_low_output_iterations(),
            no_content_wall_clock_timeout_secs: default_no_content_wall_clock_timeout_secs(),
            command_idle_timeout_secs: default_command_idle_timeout_secs(),
            auto_review: false,
            context_window_override: None,
            strict_tool_param_validation: true,
        }
    }
}

impl AgentLoopConfig {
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
        if self.agent_timeout_secs > 86400 {
            return Err(ContextError(format!(
                "AgentLoopConfig.agent_timeout_secs 过大（{}s），最大允许 86400s（24h）",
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
        // no_content_timeout_secs 校验（0 表示禁用，允许；过大则警告）
        if self.no_content_timeout_secs > 3600 {
            return Err(ContextError(format!(
                "AgentLoopConfig.no_content_timeout_secs 过大（{}s），最大允许 3600s（1小时）",
                self.no_content_timeout_secs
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
        // command_idle_timeout_secs 校验：必须落在 60..=900，否则警告。
        // 运行期 getter（command_idle_timeout()）与 GUI set_config 已做实时钳制，
        // 此处仅日志告警，不在此 &self 校验中就地写入。
        if !(60..=900).contains(&self.command_idle_timeout_secs) {
            let clamped = self.command_idle_timeout_secs.clamp(60, 900);
            warn!(
                "AgentLoopConfig.command_idle_timeout_secs={} 越界，运行期会钳制到 {}（合法区间 60..=900）",
                self.command_idle_timeout_secs, clamped
            );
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

/// 根据已失败的方案生成策略调整提示
fn generate_strategy_hint(failed_approaches: &[String]) -> String {
    let mut result = String::new();
    result.push_str("\n【策略调整提示】\n");
    result.push_str("之前的尝试遇到了困难，请尝试不同的方法：\n");
    for (i, approach) in failed_approaches.iter().enumerate() {
        result.push_str(&format!("{}. {}\n", i + 1, approach));
    }
    result.push_str("建议：\n");
    result.push_str("  - 如果文件操作失败，先检查文件是否存在或路径是否正确\n");
    result.push_str("  - 如果搜索没有结果，尝试不同的关键词或更宽泛的搜索\n");
    result.push_str("  - 如果命令执行失败，检查命令语法、权限或依赖是否安装\n");
    result.push_str("  - 考虑使用更直接的工具替代多步骤组合\n");
    result.push_str("  - 如果以上方法都无效，请向用户说明问题并请求更多上下文\n");
    result
}

// =============================================================================
// System-reminder 注入（防止自主循环中的"乐观停止"）
// =============================================================================

/// 构建自主循环提醒
///
/// 在自主循环模式（多轮迭代）中每轮注入，告诉 Agent"你还在循环中，继续干活别停"。
/// autonomousLoopReminder。
fn build_autonomous_loop_reminder(iteration: usize, max_iterations: usize) -> String {
    format!(
        "<system-reminder>\n\
         自主循环第 {current}/{max} 轮：处理上方工具结果并继续下一步，任务未真正完成前不要停止。\n\
         </system-reminder>",
        current = iteration + 1,
        max = max_iterations
    )
}

/// 构建停止前提醒
///
/// 当 Agent 尝试停止但任务可能未完成时注入，强制它检查任务进度。
/// stopReminder。
fn build_stop_reminder(focus_task_id: Option<&str>) -> String {
    let task_hint = if let Some(id) = focus_task_id {
        format!("请查阅任务 {} 的进度记录（progress.md）。", id)
    } else {
        "请查阅最近活跃任务的进度记录。".to_string()
    };
    format!(
        "<system-reminder>\n\
         上一助手回合以停止结束。再次停止前，{task_hint}\n\
         对照任务规格与进度记录：未完成就继续下一步；只有规格真正满足，或需要你无法推断的用户信息时才停。\n\
         </system-reminder>",
        task_hint = task_hint
    )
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

/// 语义级写工具重复失败熔断阈值（对齐 Reasonix `repeatFailureBreakThreshold = 2`）
///
/// edit_file/multi_edit 以「old_string 锚点」为语义签名：同一条 old_string 失败
/// 达到该次数即阻塞。Read 不重置该预算——重读不会让过期的写锚点变得有效。
const WRITE_FAILURE_FUSE_THRESHOLD: u8 = 2;

/// 写工具「重复成功」循环熔断阈值（对齐 Reasonix `repeatSuccessBreakThreshold`）
///
/// 与失败熔断不同，此处针对 **同参写工具连续成功** 的循环：即使每次写入都成功，
/// 同一写工具以相同参数在同轮内重复执行 N 次，往往是模型陷入空转（反复写同一文件、
/// 反复执行相同写入型命令）。达到该次数即在执行前阻塞，提示模型换策略。
const WRITE_SUCCESS_FUSE_THRESHOLD: u8 = 3;

/// 将 old_strings 安全 join 成语义签名子串（`\u{1}` 分隔，替换内容内置分隔符）
fn sanitize_join_failed_old_strings(old_strings: &[String]) -> String {
    let seps = |s: &str| s.replace(['\u{1}', '\u{0}'], " ");
    old_strings
        .iter()
        .map(|s| seps(s))
        .collect::<Vec<_>>()
        .join("\u{1}")
}

/// 判断一条 shell 命令是否属于「写入文件型」命令（对齐 Reasonix `isShellFileWriteCommand`）
///
/// 覆盖 POSIX 与 Windows/PowerShell 的常见写文件形态：
/// - 重定向写：`>` / `>>` / `1>` 等
/// - 写文件子命令：`cat >`、`echo >`、`printf >`、`tee -a`
/// - PowerShell 卷标：`Set-Content`、`Add-Content`、`Out-File`（含 `> file`）
/// - 追加/写入类：`New-Item -ItemType File` 等
///
/// 仅检测「命令本身要写文件」，避免把纯读操作误判为写型循环工具。
fn is_shell_file_write_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_lowercase();
    // 归一化空白便于检测 `> file` 与 `>> file`
    let compact: String = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.contains(" >") || compact.starts_with('>') {
        return true;
    }
    // 常见写文件子命令（允许命令后有重定向或直接写入）
    for pat in [
        "cat >",
        "cat >>",
        "echo >",
        "echo >>",
        "printf >",
        "printf >>",
        "tee ",
        "set-content",
        "add-content",
        "out-file",
        "set-content -path",
        "new-item -itemtype file",
        "copy-nowrite",
    ] {
        if compact.contains(pat) {
            return true;
        }
        if compact.starts_with(pat.trim_start()) {
            return true;
        }
    }
    false
}

/// 归一化 shell 写入命令：压缩空白、去首尾空格，用于生成稳定的成功签名
fn normalize_shell_command(cmd: &str) -> String {
    cmd.split_whitespace().collect::<Vec<_>>().join(" ")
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

    /// 提示缓存（可选，用于缓存系统提示词前缀，减少重复传输）
    prompt_cache: Option<PromptCache>,

    /// 流式事件发送端
    event_tx: mpsc::Sender<AgentStreamEvent>,

    /// 流式事件接收端（外部消费者通过 subscribe 获取）
    /// 使用 Option 包装，subscribe 时 take 出来，后续调用返回 None
    event_rx: Option<mpsc::Receiver<AgentStreamEvent>>,

    /// 对话历史（维护完整的消息序列，用于发送给模型）
    messages: Vec<ChatMessage>,

    /// 与外部共享的实时历史镜像（可选）。
    ///
    /// 由 GUI/CLI 通过 `install_messages_mirror()` 安装。每轮构建 Prompt 前
    /// 以非阻塞方式把 `messages` 同步进去，使宿主在 `abort()`（用户插话/停止）
    /// 或进程异常退出时，仍能取到**本轮已产生的工具调用与结果**，
    /// 而不是回退到「本轮开始前」的旧历史。未安装时为 None，零开销。
    messages_mirror: Option<Arc<tokio::sync::RwLock<Vec<ChatMessage>>>>,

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

    /// 当前任务目标（run/run_single 开始时捕获的真实用户任务，权威来源）。
    ///
    /// 上下文压缩后的强制续行提醒、进度摘要均以此为准，避免从消息历史中
    /// 误取 few-shot 示例或注入的项目上下文（如 SINOCODE.md）当作"原始任务目标"，
    /// 从而导致压缩后模型无端输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
    task_goal: String,

    /// 扩展思考配置
    extended_thinking: ExtendedThinkingConfig,

    /// 长期记忆管理器（可选）
    memory: Option<MemoryManager>,

    /// 待审批的工具调用列表
    pending_tool_calls: Vec<ToolCall>,

    /// 被拒绝的工具调用 ID 集合（审批通过后，记录被拒绝的工具 ID）
    pending_rejected_ids: HashSet<String>,

    /// 执行器层面权限被拒的工具调用及原因（step_execute 中捕获的 PermissionDenied）
    ///
    /// 当工具在执行阶段返回 PermissionDenied 错误时，不直接反馈给模型，
    /// 而是保存到这里并触发 PermissionRequired 事件，让用户选择
    /// （拒绝/加入白名单/允许），用户选择后继续执行。
    pending_permission_denied: Vec<(ToolCall, String)>,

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

    /// 待处理的 ask_user 工具调用 ID（WaitingApproval 处理时使用）
    pending_user_input: Option<String>,

    /// 项目根目录（用于生成计划文件）
    project_root: PathBuf,

    /// Plan Mode 下记录的计划步骤
    planned_steps: Vec<PlannedStep>,

    /// 最近一次生成的计划文件路径（项目相对路径，便于压缩后引用时省 token）
    plan_file_path: Option<String>,

    /// Append-only 会话日志（可选，用于增量持久化）
    session_log: Option<SessionLog>,

    /// 流式规则引擎（TTSR：正则匹配流式输出，触发时中止+注入+重试）
    stream_rules: crate::stream_rules::StreamRuleEngine,

    /// 树形任务跟踪（持久化到 .sinocode/task_tree.md）
    task_tree: crate::task_tree::TaskTree,

    /// 停止提醒是否已注入（防止无限循环）
    stop_reminder_injected: bool,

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

    /// 上一次 Goal Gate 拦截时的 `tool_call_count`。
    ///
    /// 用于区分「模型反复复读同一份总结」与「模型做了新工作后再次收尾」：
    /// 只有拦截后仍无新工具调用时，才抑制再次拦截（v1.0.478 防复读）。
    /// 2026-10-23 实证：长用户轮次中一次性闩锁早已耗尽，模型在 todo 仍
    /// pending/in_progress 时输出总结被直接放行，发布任务未完成就结束。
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

    /// MCP 后台健康监控 watchdog 任务句柄
    ///
    /// 每次 `set_mcp_clients` / `set_mcp_clients_shared` 时重建。
    /// 旧句柄先 abort 再替换，避免重复 watchdog。
    mcp_watchdog_handles: Vec<tokio::task::JoinHandle<()>>,

    /// 异步工具（后台任务）登记表。
    ///
    /// 工具返回带 `async_pending` 标记的结果时在此登记，主循环继续推进；
    /// 后台任务完成时把同一条 tool_result 的内容就地回填。
    /// 详见 `crate::async_tool` 与 `docs/plan-async-tool-result.md`。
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
    locked_tools: Option<Vec<ToolDefinition>>,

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
}

/// 判断命令串是否包含**写操作**（已假定入参为小写）
///
/// # 为什么单独抽成函数（v1.0.426）
///
/// 原先这段判据内联在配置文件保护分支里，无法被单元测试覆盖。
/// 而一旦把 `|`（管道）从链式操作符中移除，本列表就升级为拦截
/// 「以只读命令开头、管道后面偷偷写文件」的**唯一防线** ——
/// 漏一个 cmdlet 就是一条实际可利用的绕过路径。
///
/// # 必须穷尽的原因（一个真实漏洞）
///
/// 原先只列了 `tee `（带空格，bash 风格），PowerShell 的写法却是
/// `Tee-Object`（连字符）。若不补 `tee-object`，命令
///
/// ```powershell
/// Get-Content .env | Tee-Object -FilePath .env
/// ```
///
/// 既不含写操作符，又以 `get-content` 开头被判为只读 → **直接放行，.env 被覆写**。
/// 这类 cmdlet 必须在列表中显式补齐；宁可多拦，不可漏拦。
fn has_shell_write_operator(cmd_lower: &str) -> bool {
    [
        // ── 重定向 ──
        ">",
        ">>",
        // ── Unix 工具 ──
        "tee ",
        "tee-object",
        "sed -i",
        "dd of=",
        "install -m",
        "rsync",
        "tar -x",
        "cpio",
        "cp ",
        "copy ",
        "mv ",
        "move ",
        "rm ",
        "del ",
        // ── Git 还原类 ──
        "git checkout",
        "git restore",
        // ── PowerShell 写 content ──
        "set-content",
        "add-content",
        "clear-content",
        "out-file",
        // ── PowerShell 导出类 ──
        "export-csv",
        "export-clixml",
        // ── PowerShell 对象写 operations ──
        "new-item",
        "remove-item",
        "copy-item",
        "move-item",
        "rename-item",
        "clear-item",
        // ── PowerShell 危险执行 ──
        "invoke-expression",
        "start-process",
        // ── .NET IO 直接写 ──
        "[io.file]::writealltext",
        "[io.file]::appendalltext",
        "[io.file]::copy",
        "[io.file]::move",
        "[io.file]::delete",
        "[system.io.file]::writealltext",
        "[system.io.file]::appendalltext",
        "[system.io.file]::copy",
        "[system.io.file]::move",
        "[system.io.file]::delete",
    ]
    .iter()
    .any(|p| cmd_lower.contains(p))
}

/// 剥掉 PowerShell 命令开头的变量赋值前缀，返回「实际执行的命令」部分。
///
/// # 为什么要剥（v1.0.426）
///
/// 只读判定用 `starts_with("get-content ")` 这类前缀匹配，而 PowerShell 里
/// 「先存进变量再处理」是极常见写法：
///
/// ```powershell
/// $c = Get-Content .env -ErrorAction SilentlyContinue
/// ```
///
/// 此时命令以 `$c = ` 开头，前缀匹配必然失败 → 纯只读命令被误判为「非只读」
/// → 配置文件保护把合法的读取请求拦下。
///
/// # 处理的两种形式
///
/// - 标量赋值：`$c = Get-Content ...`、`$x=$y = cmd ...`
/// - 命令式赋值（PowerShell 特有）：`@(Get-Content ...) = ...` 这类**输出流**
///   赋值写法。注意其括号内才是真正要执行的命令。
///
/// # 不处理的情况（宁严勿松）
///
/// 剥不出上述前缀时**原样返回** —— 只读白名单仍只认已知的只读命令，
/// 因此放行范围不会因为本函数而扩大；真正的写操作仍由
/// [`has_shell_write_operator`] 与 `has_chain_operator` 拦截。
/// 判定一条命令是否为**纯只读**（入参须已小写）
///
/// # 与「一刀切拒绝链式命令」的区别
///
/// 旧逻辑见到 `;` / `|` / 换行就拒绝整条命令，代价是把
/// `$c = Get-Content .env; if ($c) { ... }` 这类最常见的 PowerShell 排查写法
/// 一并拒掉。这里改为**按语句逐个判定**：每个语句都必须落在只读白名单里。
///
/// # 两道防线
///
/// 1. **间接执行黑名单**：`python`、`node`、`iex` 等能在不出现任何写关键字的
///    情况下执行任意代码。这不是冗余 —— 它们是绕过 `has_shell_write_operator`
///    关键字扫描的主要途径。
/// 2. **逐语句只读白名单**：每条语句要么是只读命令，要么是控制流关键字。
///    控制块内部由第 1 道 + `has_shell_write_operator` 交叉兜住。
fn command_is_read_only(cmd_lower: &str) -> bool {
    // ── 防线一：间接执行（命中即否）──────────────────────────────────────
    // 这些解释器/宿主能在语句内部执行任意代码而不出现任何写关键字，
    // 是绕过 has_shell_write_operator 关键字扫描的主要途径。
    const INDIRECT_EXEC: &[&str] = &[
        "python",
        "perl",
        "ruby",
        "php ",
        "node ",
        "deno ",
        "lua ",
        "osascript",
        "curl ",
        "wget ",
        "bash ",
        "sh ",
        "zsh ",
        "pwsh",
        "powershell",
        "cmd ",
        "cmd.exe",
        "eval ",
        "iex ",
        "wscript",
        "cscript",
    ];
    if INDIRECT_EXEC.iter().any(|p| cmd_lower.contains(p)) {
        return false;
    }

    const READONLY_VERBS: &[&str] = &[
        "cat ",
        "ls ",
        "type ",
        "head ",
        "tail ",
        "get-content ",
        "get-childitem ",
        "get-item ",
        "show-content ",
        "grep ",
        "findstr ",
        "file ",
        "stat ",
        "wc ",
        "dir ",
        "more ",
        "less ",
        "echo ",
        "write-host ",
        "write-output ",
    ];

    // PowerShell / bash 控制流：本身不改文件，块内写操作由防线一与写关键字扫描兜底
    const CONTROL_KEYWORDS: &[&str] = &[
        "if ", "if(", "else", "elseif", "for ", "for(", "foreach ", "foreach(", "while ", "while(",
        "do ", "switch ", "switch(", "try ", "try{", "catch", "finally",
    ];

    for stmt in cmd_lower.split([';', '\n', '\r']) {
        // `&&` / `||` 与 `;` 同为语句分隔符；注意必须在拆 `|` 之前处理 `||`
        for stmt in stmt.split("&&").flat_map(|s| s.split("||")) {
            let core = strip_powershell_assignment(stmt.trim()).trim_start();
            if core.is_empty() {
                continue;
            }
            let ok = READONLY_VERBS.iter().any(|v| core.starts_with(v))
                || CONTROL_KEYWORDS.iter().any(|k| core.starts_with(k));
            if !ok {
                return false;
            }
        }
    }
    true
}

fn strip_powershell_assignment(cmd: &str) -> &str {
    let s = cmd.trim_start();

    // 形式一：`@(...) = ` —— 命令式赋值，命令在括号内
    // 用手写扫描找与 `@(` 配对的 `)`，避免误切嵌套括号。
    if s.starts_with("@(") {
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut close = None;
        // 跳过字符串字面量，避免 `')'` 之类内容干扰括号配对
        let mut in_str: Option<u8> = None;
        for (i, &b) in bytes.iter().enumerate() {
            match in_str {
                Some(q) => {
                    if b == q {
                        in_str = None;
                    }
                }
                None => match b {
                    b'\'' | b'"' => in_str = Some(b),
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(i);
                            break;
                        }
                    }
                    _ => {}
                },
            }
        }
        if let Some(ci) = close {
            // 仅当`) `之后紧跟赋值号时才认定为命令式赋值
            let after = s[ci + 1..].trim_start();
            if after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>") {
                let inner = s[2..ci].trim();
                if !inner.is_empty() {
                    return strip_powershell_assignment(inner);
                }
            }
        }
        return s;
    }

    // 形式二：`$name = `（可连续：`$a = $b = cmd`）
    // 必须校验 `$` 后紧跟合法变量名，且跳过空格后才见 `=`，
    // 以免把 `$env:PATH` 之类的引用或比较表达式误当成赋值。
    let mut rest = s;
    loop {
        let t = rest.trim_start();
        let Some(after_dollar) = t.strip_prefix('$') else {
            return rest;
        };
        let name_len = after_dollar
            .char_indices()
            .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
            .map(|(i, c)| i + c.len_utf8())
            .last()
            .unwrap_or(0);
        if name_len == 0 {
            return rest;
        }
        let after_name = &after_dollar[name_len..];
        let after_eq = after_name.trim_start();
        // 单个 `=` 才是赋值；`==` 是比较，`=>` 不是 PowerShell 语法
        if !after_eq.starts_with('=') || after_eq.starts_with("==") || after_eq.starts_with("=>") {
            return rest;
        }
        let cmd_part = after_eq[1..].trim_start();
        if cmd_part.is_empty() {
            return rest;
        }
        rest = cmd_part;
    }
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
// 辅助函数
// =============================================================================

/// 截断字符串到指定长度（字符级别，UTF-8 安全）
fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

/// 将各维度审查结果汇总为一段紧凑的 Markdown 小结（auto_review 回写用）。
///
/// - 每个维度一行评分 + 问题数；
/// - 只展开 critical/high/medium 问题（low/info 仅计数），每维度最多 5 条，
///   防止问题过多撑爆上下文；
/// - `changed_files` 非空时在开头列出审查作用域。
fn format_review_summary(results: &[ReviewResult], changed_files: &[String]) -> String {
    let mut md = String::from("### 自动代码审查小结\n");
    if changed_files.is_empty() {
        md.push_str("> 作用域：未定位到本轮变更文件，已对全项目做只读审查（耗时/成本更高）\n");
    } else {
        md.push_str(&format!(
            "> 作用域：本轮变更文件 {} 个（git 工作区/最近提交）\n",
            changed_files.len()
        ));
    }

    let mut total_real_issues = 0usize;
    for r in results {
        let serious = r
            .issues
            .iter()
            .filter(|i| {
                matches!(
                    i.severity.to_lowercase().as_str(),
                    "critical" | "high" | "medium"
                )
            })
            .count();
        total_real_issues += serious;
        md.push_str(&format!(
            "\n**{}**：评分 {}/10，问题 {} 个（严重/高/中 {}）\n",
            r.dimension,
            r.score,
            r.issues.len(),
            serious
        ));
        for issue in r
            .issues
            .iter()
            .filter(|i| {
                matches!(
                    i.severity.to_lowercase().as_str(),
                    "critical" | "high" | "medium"
                )
            })
            .take(5)
        {
            let loc = match (&issue.file_path, issue.line_number) {
                (Some(p), Some(n)) => format!("`{}:{}` ", p, n),
                (Some(p), None) => format!("`{}` ", p),
                _ => String::new(),
            };
            md.push_str(&format!(
                "- [{}] {}{}",
                issue.severity.to_uppercase(),
                loc,
                issue.description
            ));
            if let Some(fix) = &issue.fix_suggestion {
                md.push_str(&format!("（建议：{}）", fix));
            }
            md.push('\n');
        }
    }

    if total_real_issues == 0 {
        md.push_str("\n未发现严重/高/中等级问题。");
    } else {
        md.push_str("\n请在交付前确认以上问题；如需修复可直接要求处理。");
    }
    md
}

/// 从子代理输出中解析审查结果
///
/// 尝试从 LLM 的文本输出中提取结构化的审查信息。
/// 如果解析失败，将原始输出作为建议返回。
fn parse_review_output(dimension: &ReviewDimension, output: &str) -> ReviewResult {
    let mut score: u8 = 8;
    let mut issues: Vec<ReviewIssue> = Vec::new();
    let mut suggestions: Vec<String> = Vec::new();

    // 尝试提取评分
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## 评分") || trimmed.starts_with("# 评分") {
            // 尝试从 "## 评分: X/10" 或 "## 评分：X/10" 中提取数字
            // 同时支持 ASCII 冒号和全角冒号
            let after_label = if let Some(pos) = trimmed.find('：') {
                &trimmed[pos + '：'.len_utf8()..]
            } else if let Some(pos) = trimmed.find(':') {
                &trimmed[pos + 1..]
            } else {
                continue;
            };
            let num_str: String = after_label
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(s) = num_str.parse::<u8>() {
                if (1..=10).contains(&s) {
                    score = s;
                }
            }
        }
    }

    // 解析问题行（格式: - [严重程度] 文件:行号 - 描述 (修复建议)）
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("- [") {
            // 提取严重程度
            if let Some(end_bracket) = trimmed.find(']') {
                let severity = trimmed[3..end_bracket].trim().to_string();
                let rest = &trimmed[end_bracket + 1..].trim_start();

                // 尝试提取文件路径和行号
                let (file_path, line_number, description, fix_suggestion) =
                    parse_issue_detail(rest);

                issues.push(ReviewIssue {
                    severity,
                    file_path,
                    line_number,
                    description,
                    fix_suggestion,
                });
            }
        } else if trimmed.starts_with("- ") && !trimmed.starts_with("- [") {
            // 普通建议行
            suggestions.push(trimmed[2..].trim().to_string());
        }
    }

    ReviewResult {
        dimension: dimension.to_string(),
        issues,
        score,
        suggestions,
    }
}

/// 解析问题详情
fn parse_issue_detail(rest: &str) -> (Option<String>, Option<u32>, String, Option<String>) {
    // 尝试匹配 "文件:行号 - 描述 (修复建议)" 格式
    let rest = rest.trim_start_matches('-').trim();

    // 尝试提取修复建议（括号内的内容）
    let (main_part, fix_suggestion) = if let Some(start) = rest.rfind('(') {
        if let Some(end) = rest.rfind(')') {
            if start < end {
                let fix = rest[start + 1..end].trim().to_string();
                let main = rest[..start].trim().to_string();
                (main, Some(fix))
            } else {
                (rest.to_string(), None)
            }
        } else {
            (rest.to_string(), None)
        }
    } else {
        (rest.to_string(), None)
    };

    // 尝试从 main_part 中提取文件路径和行号
    let dash_pos = main_part.find(" - ");
    if let Some(pos) = dash_pos {
        let location_part = main_part[..pos].trim();
        let description = main_part[pos + 3..].trim().to_string();

        // 尝试解析 "文件:行号" 格式
        if let Some(colon_pos) = location_part.rfind(':') {
            let file_str = location_part[..colon_pos].trim().to_string();
            let line_str = &location_part[colon_pos + 1..];
            let line_num = line_str.trim().parse::<u32>().ok();
            (Some(file_str), line_num, description, fix_suggestion)
        } else {
            (
                Some(location_part.to_string()),
                None,
                description,
                fix_suggestion,
            )
        }
    } else {
        (None, None, main_part, fix_suggestion)
    }
}

/// 从子代理输出中解析简化结果
///
/// 尝试从 LLM 的文本输出中提取结构化的简化信息。
fn parse_simplify_output(file_path: &str, output: &str) -> SimplifyResult {
    let mut complexities: Vec<ComplexityIssue> = Vec::new();
    let mut suggestions: Vec<SimplifySuggestion> = Vec::new();
    let mut lines_savable: u32 = 0;

    // 第一遍：解析复杂性问题，但跳过简化建议区域的行
    let mut in_suggestions_section = false;
    for line in output.lines() {
        let trimmed = line.trim();

        // 跟踪是否进入简化建议区域
        if trimmed.starts_with("## 简化建议") {
            in_suggestions_section = true;
            continue;
        }
        if trimmed.starts_with("## ") && in_suggestions_section {
            in_suggestions_section = false;
        }

        // 解析复杂性问题（格式: - [类型] 位置 - 描述），跳过简化建议区域
        if !in_suggestions_section && trimmed.starts_with("- [") && !trimmed.contains("位置") {
            if let Some(end_bracket) = trimmed.find(']') {
                let issue_type = trimmed[3..end_bracket].trim().to_string();
                let rest = &trimmed[end_bracket + 1..].trim_start();
                let rest = rest.trim_start_matches('-').trim();

                let dash_pos = rest.find(" - ");
                if let Some(pos) = dash_pos {
                    let location = rest[..pos].trim().to_string();
                    let description = rest[pos + 3..].trim().to_string();
                    complexities.push(ComplexityIssue {
                        issue_type,
                        location,
                        description,
                    });
                } else {
                    complexities.push(ComplexityIssue {
                        issue_type,
                        location: String::new(),
                        description: rest.to_string(),
                    });
                }
            }
        }

        // 解析可节省行数（同时支持 ASCII 冒号和全角冒号）
        if trimmed.contains("可节省行数") {
            let num_str = if let Some(pos) = trimmed.find('：') {
                let after = &trimmed[pos + '：'.len_utf8()..];
                after
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            } else if let Some(pos) = trimmed.find(':') {
                let after = &trimmed[pos + 1..];
                after
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            } else {
                String::new()
            };
            if let Ok(n) = num_str.parse::<u32>() {
                lines_savable = n;
            }
        }
    }

    // 将非问题、非元数据的行作为简化建议
    let mut in_suggestions = false;
    let mut current_suggestion: Option<SimplifySuggestion> = None;

    for line in output.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with("## 简化建议") {
            in_suggestions = true;
            continue;
        }
        if trimmed.starts_with("## ") && in_suggestions {
            in_suggestions = false;
            if let Some(s) = current_suggestion.take() {
                suggestions.push(s);
            }
            continue;
        }

        if in_suggestions && trimmed.starts_with("- [") {
            // 保存之前的建议
            if let Some(s) = current_suggestion.take() {
                suggestions.push(s);
            }

            if let Some(end_bracket) = trimmed.find(']') {
                let suggestion_type = trimmed[3..end_bracket].trim().to_string();
                let description = trimmed[end_bracket + 1..]
                    .trim_start_matches('-')
                    .trim()
                    .to_string();
                current_suggestion = Some(SimplifySuggestion {
                    suggestion_type,
                    description,
                    original: None,
                    simplified: None,
                });
            }
        } else if in_suggestions {
            if let Some(ref mut s) = current_suggestion {
                if trimmed.starts_with("原始:") || trimmed.starts_with("原始：") {
                    let code = trimmed
                        .trim_start_matches("原始:")
                        .trim_start_matches("原始：")
                        .trim();
                    s.original = Some(
                        code.trim_start_matches('`')
                            .trim_end_matches('`')
                            .to_string(),
                    );
                } else if trimmed.starts_with("简化:") || trimmed.starts_with("简化：") {
                    let code = trimmed
                        .trim_start_matches("简化:")
                        .trim_start_matches("简化：")
                        .trim();
                    s.simplified = Some(
                        code.trim_start_matches('`')
                            .trim_end_matches('`')
                            .to_string(),
                    );
                }
            }
        }
    }

    // 保存最后一个建议
    if let Some(s) = current_suggestion.take() {
        suggestions.push(s);
    }

    SimplifyResult {
        file_path: file_path.to_string(),
        complexities,
        suggestions,
        lines_savable,
    }
}

// =============================================================================
// 单元测试
// =============================================================================

mod async_tools;
mod construct;
mod failure_guard;
mod git_snapshot;
mod goal_gate;
mod hooks_sandbox;
mod mcp_tools;
mod memory_accessors;
mod model_chain;
mod persistence_effort;
mod review;
mod run_loop;
mod run_single;
mod state_machine;
mod step_decide;
mod step_infer;
mod step_prompt;
mod stream_inference;
mod task_completion;
#[cfg(test)]
mod tests;
mod tool_execution;
mod tool_recovery;
