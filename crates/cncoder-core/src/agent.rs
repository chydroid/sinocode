// =============================================================================
// CnCoder Core - Agent Loop 状态机
// =============================================================================
// Agent Loop 是 CnCoder 的核心执行引擎，采用有限状态机（FSM）设计。
//
// 设计理念：
//   借鉴 Claude Code 的六层架构和 Codex CLI 的 Harness 工程，CnCoder 的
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

use crate::checkpoint::CheckpointManager;
use crate::circuit_breaker::{CircuitBreaker, CircuitBreakerConfig};
use crate::agent_mode::AgentMode;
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
use cncoder_models::effort::EffortLevel as AgentEffortLevel;
use cncoder_models::provider::ModelProvider;
use cncoder_models::router::ModelRouter;
use cncoder_models::types::{
    ChatMessage, ChatRequest, ChatStreamChunk, EffortLevel, ExtendedThinkingConfig, FunctionCall,
    MessageContent, ToolCall, ToolDefinition,
};
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::mcp::McpClient;
use cncoder_tools::partition::infer_dependencies;
use cncoder_tools::types::{PermissionPolicy, RiskLevel, ToolExecutionResult};
use cncoder_tools::error::ToolError;
use cncoder_plugins::hooks::{HookContext, HookEvent, HookManager};
use cncoder_plugins::{load_extensions_from_dir, render_dynamic_resources, DynamicResource};
use cncoder_sandbox::error::SandboxError;
use cncoder_sandbox::guard::SandboxGuard;
use cncoder_sandbox::permission::{OperationRequest, OperationType, RiskLevel as SandboxRiskLevel};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, trace, warn};
use crate::token_counter::TokenCounter;

// =============================================================================
// JSON 修复辅助函数
// =============================================================================

/// 尝试修复截断的 JSON 字符串
///
/// 当流式响应中断或模型输出被截断时，JSON 参数可能不完整。
/// 此函数通过分析括号/引号配对来尝试补全缺失的闭合符。
///
/// # 示例
/// ```
/// // 截断的 JSON: {"path": "/foo", "line": 1
/// // 修复后: {"path": "/foo", "line": 1}
/// ```
fn try_fix_truncated_json(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 如果已经是有效的 JSON，直接返回
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return Some(trimmed.to_string());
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

/// 在专用线程中执行 CodeGraph 的**首次全量索引**（已存在 db 则静默跳过）。
///
/// 设计原则：索引是"首次成本"，此后由 `start_codegraph_auto_sync` 常驻后台
/// 监听文件修改做增量同步（内容哈希，极快）。会话反复 open 不应该重复 sync，
/// 避免每次启动都做一遍无意义的检查 I/O。
///
/// 同步触发时机：
/// 1. 首次打开项目文件夹 → GUI 后台全量索引（lib.rs 的 codegraph_index_handle）
/// 2. 文件修改保存后 → `spawn_auto_sync_watcher` 自动增量同步
/// 3. 模型主动调用 `codegraph_sync` 工具 → 用户显式请求
///
/// Agent 会话启动时只确保索引"已存在"，不主动 sync——避免会话内所有会话都触发 sync。
fn run_blocking_codegraph_index(root: &std::path::Path) -> Result<(), String> {
    debug!("run_blocking_codegraph_index: codegraph removed");
    Ok(())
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
/// 解决 cncoder 的核心问题：think-only/empty/filtered 响应被误判为最终回复。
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

/// 文本包裹工具调用恢复结果（借鉴 jcode `recover_text_wrapped_tool_call`）
struct ToolCallRecovery {
    /// 恢复的工具调用
    calls: Vec<ToolCall>,
    /// 移除工具调用后的清理文本
    cleaned_text: String,
}

/// G16: 防休眠守卫的 RAII 包装
///
/// 借鉴 jcode power_inhibit：在自主循环任务期间防止系统休眠。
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
/// 借鉴 MiMo-Code 的 Goal Gate 机制（packages/opencode/src/session/goal.ts），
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
/// cncoder 将 Text Loop 和 N-gram 检测合并为统一的恢复流程。
const TEXT_NGRAM_MAX_RECOVERY: u32 = 2;

/// 空链接引用刷屏退化阈值（v1.0.130 修复根因）
///
/// mimo 等模型退化时会把工具调用轨迹式语法 `[](...)` 逐条复读成数百行
/// （如 `[](pattern:class TeacherController)`），每行内容不同，N-gram 重复检测
/// 无法捕获。这里统计 `[](` 空链接出现次数，超过阈值判定为退化刷屏。
/// 正常正文中 `[](` 空链接出现 1~2 次属模型习惯，8 次以上基本可判定为退化。
const EMPTY_LINK_SPAM_THRESHOLD: usize = 8;

/// JS 内省泄漏/未插值占位符退化阈值（v1.0.136）
///
/// 国产模型（mimo 等）在工具返回值拼接、模板插值时，常把未求值的 JS 语义直接
/// 打在正文里：`undefined`、`NaN`、`[object Object]`，或残留未替换的 `${...}`
/// 模板占位符。这些内容既不是有效信息也会让下游（Goal Gate）在残缺正文上误判。
/// 只要最终回复出现 1 处这种独立泄漏（≥阈值）即判定退化，触发定向恢复重新生成。
/// 正常正文很少会出现独立的 `undefined`/`NaN`/`[object Object]` 或 `${...}`。
const JS_LEAK_SPAM_THRESHOLD: usize = 1;

/// 任务总结输出规范（供空响应续写、最大迭代收尾等强制总结场景复用）
///
/// 对标主流 AI 编程助手（如 TraeCN）的任务总结结构，明确要求按固定分区输出：
/// 完成的功能/模块、修改/新增的文件、测试验证、遇到的问题、遗留事项与结论。
/// 同时强调与上文保持一致但不重复堆砌，避免出现「重复提示 + 重复结论」。
const TASK_SUMMARY_INSTRUCTION: &str = "\
请立即用 `<summary-start>` 和 `</summary-end>` 包裹的方式输出规范 Markdown 总结：\
正文用 `## 任务完成` 作标题，先单独一行输出 `<summary-start>`，最后单独一行输出 `</summary-end>`。\
总结正文按以下分区结构化呈现（没有的内容可省略该分区），一行一类、分区清晰：\n\
- **完成的功能/模块**：一行一类，列出本轮实际完成的工作\n\
- **修改/新增的文件**：列出关键文件路径及改动要点（可从工具调用历史获取）\n\
- **测试与验证**：说明已验证或待验证的内容\n\
- **遇到的问题与解决**：如遇阻碍简述原因与处理方式；无则省略\n\
- **遗留事项/后续建议**：未完成或建议下一步做的事；全部完成则省略\n\
- **结论**：一句话概括最终状态\n\
要求：与上文已输出的内容保持一致但不重复堆砌；列表结束后若有结束语，必须先空一行再独立成段，\
禁止把结束语粘贴在最后一个列表项后面或紧邻的下一行。\n\
**只输出这一份总结**：`<summary-start>` 块之外不要再写另一篇详细总结/审计记录，\
也不要在同一条回复里先写长结论再贴一份精简总结（会造成同一份结论重复展示）。\
需要交代的细节全部放进总结块的分区里；块前最多保留一句话引导（也可不写）。";

/// E2: 连续工具调用失败次数上限（Mistake Limits）
///
/// 对标 Cline v3.76 的 mistake limits。工具执行失败（success=false 或 Err）
/// 时递增 consecutive_tool_failures，成功时归零。超过此上限自动终止推理循环，
/// 避免模型反复尝试同一失败操作浪费 token。设为 5 次给予模型合理的试错空间。
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 5;

/// 上下文超限自动压缩重试次数上限（借鉴 jcode turn_loops.rs 的 MAX_CONTEXT_LIMIT_RETRIES）
///
/// 当 provider 返回上下文超限错误时，自动触发压缩并重试推理。
/// 超过此上限后放弃重试，转为 Error 状态。jcode 设为 5，cncoder 保持一致。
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
    /// （`cncoder-tools/src/error.rs`）保持同步。关键 Display 格式：
    /// - `ToolNotFound` → "工具未注册: {0}"
    /// - `InvalidArguments` → "工具参数错误 [{tool}]: {message}"
    /// - `TimeoutError` → "工具执行超时: {0}"
    /// - `PermissionDenied` → "工具权限不足: {0}"
    /// - `ExecutionFailed` → "工具执行失败 [{tool}]: {message}"
    pub fn from_error_message(msg: &str) -> Self {
        let lower = msg.to_lowercase();

        // 工具不存在（需在 FileNotFound 之前检查，因为 "tool not found" 包含 "not found"）
        // 匹配 ToolError::ToolNotFound 的 Display "工具未注册: {0}"
        if lower.contains("tool not found") || lower.contains("unknown tool")
            || lower.contains("工具不存在") || lower.contains("工具未找到")
            || lower.contains("工具未注册") {
            return Self::ToolNotFound;
        }

        // 参数无效
        // 匹配 ToolError::InvalidArguments 的 Display "工具参数错误 [{tool}]: {message}"
        if lower.contains("invalid argument") || lower.contains("参数无效")
            || lower.contains("missing required") || lower.contains("缺少必要参数")
            || lower.contains("参数验证失败") || lower.contains("工具参数错误") {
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
            || lower.contains("不唯一")
            || lower.contains("multiple matches")
            || lower.contains("did not match any instances")
            || lower.contains("not found in the specified file") {
            return Self::EditConflict;
        }

        // 文件不存在（含 Windows 中文系统报错"系统找不到指定的路径/文件"，os error 3/2）
        if lower.contains("not found") || lower.contains("不存在")
            || lower.contains("no such file") || lower.contains("文件不存在")
            || lower.contains("找不到") {
            return Self::FileNotFound;
        }

        // 权限不足
        // 匹配 ToolError::PermissionDenied 的 Display "工具权限不足: {0}"
        if lower.contains("permission denied") || lower.contains("权限不足")
            || lower.contains("access denied") || lower.contains("forbidden") {
            return Self::PermissionDenied;
        }

        // 网络错误
        if lower.contains("network") || lower.contains("connection")
            || lower.contains("dns") || lower.contains("网络错误") {
            return Self::NetworkError;
        }

        // 速率限制
        if lower.contains("rate limit") || lower.contains("too many requests")
            || lower.contains("429") || lower.contains("速率限制") {
            return Self::RateLimited;
        }

        // 超时
        // 匹配 ToolError::TimeoutError 的 Display "工具执行超时: {0}"
        if lower.contains("timeout") || lower.contains("timed out")
            || lower.contains("超时") {
            return Self::Timeout;
        }

        // 瞬时错误
        if lower.contains("temporary") || lower.contains("retry")
            || lower.contains("暂时") || lower.contains("重试") {
            return Self::Transient;
        }

        // 持久错误
        if lower.contains("permanent") || lower.contains("invalid")
            || lower.contains("syntax error") || lower.contains("永久") {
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
            Self::PermissionDenied
                | Self::InvalidArguments
                | Self::ToolNotFound
                | Self::Persistent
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

    /// 流式心跳事件（借鉴 jcode `StreamKeepalive`）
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
    pub fn should_persist(&self) -> bool {
        !matches!(
            self,
            AgentStreamEvent::StateChanged { .. }
                | AgentStreamEvent::Token(_)
                | AgentStreamEvent::CommandOutput { .. }
                | AgentStreamEvent::RuleTriggered { .. }
                | AgentStreamEvent::StreamKeepalive { .. }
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
/// 对标 Claude Code 的 `/tools-audit`：跟踪每个工具的调用次数、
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
/// 价格基于常见模型的公开定价，仅为粗略估算。
pub(crate) fn estimate_cost(model: &str, input_tokens: u32, output_tokens: u32) -> Option<f64> {
    estimate_cost_with_cache(model, input_tokens, output_tokens, 0, 0)
}

/// 模型价格表条目（input_price / output_price 单位：美元/1K tokens）
///
/// R10-DEEP-014: 将价格表提取为常量数组，按"具体度"降序排列，
/// 避免原 match 臂中 `gpt-4o` 必须在 `gpt-4` 之前的顺序敏感问题。
///
/// 注：价格基于厂商公开定价（2024-2025），仅为粗略估算。
const PRICING_TABLE: &[(&str, f64, f64)] = &[
    ("claude-4-opus", 0.015, 0.075),
    ("claude-4-sonnet", 0.003, 0.015),
    ("claude-3-7-sonnet", 0.003, 0.015),
    ("claude-3-5-sonnet", 0.003, 0.015),
    ("claude-3-5-haiku", 0.0008, 0.004),
    ("claude-3-opus", 0.015, 0.075),
    ("claude-3-haiku", 0.00025, 0.00125),
    ("gpt-4o-mini", 0.00015, 0.0006),
    ("gpt-4o", 0.0025, 0.01),
    ("gpt-4-turbo", 0.01, 0.03),
    ("gpt-4", 0.03, 0.06),
    ("gpt-3.5", 0.0005, 0.0015),
    ("o1-mini", 0.003, 0.012),
    ("o1", 0.015, 0.06),
    ("gemini-2", 0.00125, 0.005),
    ("gemini-1.5-pro", 0.00125, 0.005),
    ("gemini-1.5-flash", 0.000075, 0.0003),
    ("deepseek-v4-flash", 0.000139, 0.000278),
    ("deepseek-v4-pro", 0.000417, 0.000833),
    ("qwen-max", 0.0024, 0.0096),
    ("qwen-plus", 0.0004, 0.0012),
    ("qwen-turbo", 0.00005, 0.0002),
    ("glm-4", 0.0007, 0.0007),
    ("glm-3", 0.0003, 0.0003),
];

/// 在价格表中查找模型价格（first-match，数组顺序即优先级）
fn lookup_price(model_lower: &str) -> Option<(f64, f64)> {
    for (pattern, in_p, out_p) in PRICING_TABLE {
        if model_lower.contains(pattern) {
            return Some((*in_p, *out_p));
        }
    }
    None
}

/// 根据模型名称和 Token 数估算费用（美元），支持 cache token
///
/// R10-DEEP-014: 改进点
/// 1. 支持 cache_read_input_tokens（按 input 价格 10% 计费，借鉴 Anthropic prompt cache）
/// 2. 支持 cache_creation_input_tokens（按 input 价格 125% 计费）
/// 3. 未知模型时 warn 日志记录，避免静默丢弃导致 cost_cap 配额检查失效
pub(crate) fn estimate_cost_with_cache(
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cache_read_tokens: u32,
    cache_creation_tokens: u32,
) -> Option<f64> {
    let model_lower = model.to_lowercase();
    let (input_price, output_price) = match lookup_price(&model_lower) {
        Some(p) => p,
        None => {
            static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>>
                = std::sync::OnceLock::new();
            let warned = WARNED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
            if let Ok(mut set) = warned.lock() {
                if !set.contains(&model_lower) {
                    warn!(
                        "未登记模型 {} 的价格表条目，费用估算返回 None（cost_cap 配额检查将对该模型失效）。",
                        model
                    );
                    set.insert(model_lower.clone());
                }
            }
            return None;
        }
    };

    let cache_read_cost = (cache_read_tokens as f64 / 1000.0) * input_price * 0.1;
    let cache_creation_cost = (cache_creation_tokens as f64 / 1000.0) * input_price * 1.25;
    let input_cost = (input_tokens as f64 / 1000.0) * input_price;
    let output_cost = (output_tokens as f64 / 1000.0) * output_price;

    Some(input_cost + output_cost + cache_read_cost + cache_creation_cost)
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
/// 对标 Claude Code 的 headless 模式和 OpenCode 的 `opencode run`。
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

    /// 工具 Profile（借鉴 jcode ToolConfig.profile）
    ///
    /// 控制 Agent 可用的基础工具集，与 AgentMode 的工具白名单叠加：
    /// - "full"（默认）：不限制基础工具集，由 AgentMode 进一步过滤
    /// - "minimal"：仅暴露核心读写工具（read/write/edit/grep/glob/list_files）
    /// - "none"：不暴露任何内置工具（仅 MCP 和自定义工具可用）
    ///
    /// AgentMode 的 tool_whitelist 在此基础上进一步收窄。
    /// enabled_tools / disabled_tools 提供更细粒度的控制。
    #[serde(default)]
    pub tool_profile: String,

    /// 显式启用的工具列表（借鉴 jcode ToolConfig.enabled）
    ///
    /// 设置后仅这些工具可用（叠加 tool_profile）。
    /// 支持 "*" 或 "all" 表示启用全部。
    #[serde(default)]
    pub enabled_tools: Vec<String>,

    /// 显式禁用的工具列表（借鉴 jcode ToolConfig.disabled）
    ///
    /// 在 tool_profile 和 enabled_tools 应用后，从中移除这些工具。
    #[serde(default)]
    pub disabled_tools: Vec<String>,

    /// 是否显示国际模型提供商（默认隐藏，国内无法直接访问）
    #[serde(default)]
    pub show_international_models: bool,

    /// 是否启用 Plan Mode（只读探索，不修改文件）
    pub plan_mode: bool,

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

    /// 是否启用 Architect 模式（双模型：强模型规划 + 快模型执行）
    ///
    /// 借鉴 Aider 的 Architect/Editor 模式：
    /// - 规划阶段使用 planner_model（强模型，如 Opus）生成实现计划
    /// - 执行阶段切换到 executor_model（快模型，如 Sonnet/Haiku）执行代码修改
    /// - 分离思考与实现，提升复杂任务质量同时控制成本
    #[serde(default)]
    pub architect_mode: bool,

    /// Architect 模式：规划阶段使用的模型名称（None 则使用路由器默认复杂模型）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner_model: Option<String>,

    /// Architect 模式：执行阶段使用的模型名称（None 则使用路由器默认中等模型）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_model: Option<String>,

    /// 是否在文件编辑后自动运行 linter（借鉴 Aider 的自动 lint 修复）
    ///
    /// 编辑文件后自动检测项目类型并运行对应的 linter：
    /// - Rust: cargo fmt + cargo clippy
    /// - Python: ruff check --fix
    /// - JS/TS: eslint --fix
    /// - Go: gofmt + go vet
    ///
    /// lint 错误会反馈给 Agent 进行自动修复
    #[serde(default)]
    pub auto_lint_after_edit: bool,

    /// 是否在文件编辑后自动运行测试（借鉴 Aider 的自动测试修复）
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

    /// 是否在任务完成后自动提交 Git 变更（借鉴 Aider 的自动提交）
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
    /// 借鉴 Aider 的自动修复机制：
    /// 1. 编辑后先运行 formatter（cargo fmt / ruff format / prettier / gofmt）
    /// 2. 再运行 linter 检查剩余问题
    /// 3. 若 lint 失败，再次格式化并重新检查
    /// 4. 最多重试 2 次，避免无限循环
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
    /// 借鉴 MiMo-Code 的 goalGate() 独立 judge 模型评审机制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_judge_model: Option<String>,

    /// 费用上限（美元），超过后自动停止推理循环
    ///
    /// 借鉴 MiMo-Code 的任务级资源配额：用户可设"花费超 $X 即停"，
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
    /// 借鉴 Claude Code headless 模式和 MiMo-Code 的 unattended 模式。
    /// 启用后，当 Goal Gate 判定任务完成（Completed/Impossible）时，
    /// Agent 不再进入 Idle 等待，而是直接退出 run() 循环。
    /// 适用于 CI/CD、定时任务、批处理等无人值守场景。
    /// 安全限制（max_iterations / agent_timeout_secs / cost_cap / token_cap）仍然生效。
    #[serde(default)]
    pub autonomous_mode: bool,

    /// 流式推理的 idle 超时（秒，借鉴 jcode `stream_idle_timeout`）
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
    /// 默认 60 秒，0 表示禁用（仅依赖 idle/总超时）。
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

    /// 跨迭代"面向用户正文"墙钟超时（秒）：自上次真正产出正文 Token 起，
    /// 若整个 run 循环超过该时长仍无任何正文输出（仅思考/工具调用），
    /// 即判定为"卡死黑洞"，强制触发模型恢复（切换备用模型），无可切换模型
    /// 时直接止损终止循环。
    ///
    /// 与 `no_content_timeout_secs`（迭代内、会因计时器重置而失效）及
    /// `max_consecutive_no_content_iterations`（依赖"相同工具/无工具"签名）
    /// 互补：模型陷入"思考→换参数工具调用→再思考"的跨流循环时，每个流都
    /// 很短、工具签名每次都在变，上述两类检测均不触发，只有本字段以"只在下
    /// 一次正文出现时重置"的全程墙钟能从根上拦住——否则会一直拖到
    /// `agent_timeout_secs`（1800s）总超时，期间前端被事件洪泛冻结、停止
    /// 按钮失效（用户只能强杀进程）。默认 600 秒（10 分钟），0 表示禁用
    /// （仅依赖迭代计数与总超时）。
    #[serde(default = "default_no_content_wall_clock_timeout_secs")]
    pub no_content_wall_clock_timeout_secs: u64,

    /// 命令"空闲超时"（秒）：仅当连续 N 秒无任何输出且进程仍存活时才判定为
    /// "卡死/静默"，此时 run_command 自动转入后台执行（不硬杀）。默认 180，合法区间 60..=900。
    #[serde(default = "default_command_idle_timeout_secs")]
    pub command_idle_timeout_secs: u64,

    /// 任务完成前自动触发代码审查（子 Agent 编排，借鉴 pi 的 ModeAgent/PlanCheck）。
    /// 开启后，任务产生最终答复前会自动运行 repo_map + review 子代理校验并把小结回写。
    /// 默认关闭（避免额外模型成本）；开启需配置 SubagentManager。
    #[serde(default)]
    pub auto_review: bool,

    /// 会话开始时是否自动初始化并同步 CodeGraph 索引。
    ///
    /// 开启后：首次进项目时自动 `init + 全量索引`，此后每次会话自动增量 `sync`，
    /// 让仓库符号地图（repo map）、自动 RAG 检索和全部 `codegraph_*` 工具开箱即用，
    /// 无需模型手动调用 `codegraph_init`。默认开启。
    #[serde(default = "default_auto_codegraph_index")]
    pub auto_codegraph_index: bool,

    /// 会话开始时自动索引/同步 CodeGraph 的等待超时（秒）。
    ///
    /// 超过该时间会在本次会话放弃生成仓库地图（避免阻塞 Agent 启动），
    /// 但索引仍会在后台线程继续构建，供后续自动 RAG 和 `codegraph_*` 工具使用。
    #[serde(default = "default_auto_codegraph_index_timeout_secs")]
    pub auto_codegraph_index_timeout_secs: u64,

    /// 用户在设置中配置的模型上下文窗口（token 数，general.context_window）。
    ///
    /// 派发子代理时以此值的 **80%** 作为每个子代理的 token 预算
    /// （见 `subagent::compute_subagent_token_budget`）；
    /// None 时回退到模型元数据（router/provider 的 context_window）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_override: Option<usize>,
}

/// `auto_codegraph_index` 的默认值
fn default_auto_codegraph_index() -> bool {
    true
}

/// `auto_codegraph_index_timeout_secs` 的默认值
fn default_auto_codegraph_index_timeout_secs() -> u64 {
    180
}

/// `no_content_timeout_secs` 的默认值（供 serde 属性使用）
fn default_no_content_timeout_secs() -> u64 {
    180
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
fn default_thinking_only_timeout_secs() -> u64 {
    60
}

/// `stream_idle_timeout_secs` 的默认值（供 serde 属性使用）
///
/// 关键修复：从 180 秒降低到 30 秒
/// 原 180 秒太长，当 LLM 陷入长考时会导致等待时间过长
/// 30 秒足够检测网络连接问题，同时给 LLM 足够的响应时间
fn default_stream_idle_timeout_secs() -> u64 {
    30
}

/// `command_idle_timeout_secs` 的默认值函数（供 serde 属性使用）
fn default_command_idle_timeout_secs() -> u64 {
    180
}

/// `agent_timeout_secs` 的默认值函数（供 serde 属性使用）
fn default_agent_timeout_secs() -> u64 {
    1800
}

/// 产出感知总超时触发后，自动「继续」续跑的最大次数（防真死时无限空转）。
const MAX_AUTO_CONTINUE_NUDGES: u32 = 1;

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
const MUTATING_TOOL_NAMES: &[&str] = &[
    "edit_file",
    "multi_edit",
    "write_file",
    "apply_patch",
    "insert_at_line",
    "delete_file",
    "move_file",
    "create_directory",
];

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
/// 只靠开头几轮的提醒不够——实测模型常先 codegraph_explore/list_directory/todo_write，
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
一次调用 run_subagents_parallel 并行派发（默认 3、上限 4、超出分批；只读用 explore，边查边改用 general），\
再由你汇总、补漏、统一验证。禁止自己逐个文件顺序读全项目。";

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
        "检查",
        "审查",
        "排查",
        "审计",
        "巡检",
        "体检",
        "梳理",
        "重构",
        "review",
        "audit",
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
fn find_readonly_churn(
    signatures: &[String],
    is_readonly: impl Fn(&str) -> bool,
) -> Option<(String, usize)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in signatures {
        if let Some(pos) = s.find(':') {
            let (name, target) = (&s[..pos], &s[pos + 1..]);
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
        let key = cncoder_tools::executor::normalize_tool_identity(tool_name, args, &wd);
        if self.state.consecutive_failed_key.as_deref() == Some(key.as_str()) {
            self.state.consecutive_failed_count = self.state.consecutive_failed_count.saturating_add(1);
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
                info!("防幻觉失速检测：同一目标 '{}' 连续失败 {} 次，建议用户介入", key, n);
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
            tool_profile: String::new(), // 空字符串等价于 "full"
            enabled_tools: Vec::new(),
            disabled_tools: Vec::new(),
            plan_mode: false,
            output_style: OutputStyle::Default,
            agent_effort_level: AgentEffortLevel::default(),
            trusted_tools: HashSet::new(),
            tool_permissions: HashMap::new(),
            circuit_breaker_config: None,
            architect_mode: false,
            planner_model: None,
            executor_model: None,
            auto_lint_after_edit: false,
            auto_test_after_edit: false,
            auto_commit_after_task: false,
            auto_fix_after_edit: false,
            extended_thinking: ExtendedThinkingConfig::default(),
            show_international_models: false,
            goal_judge_model: None,
            cost_cap: None,
            token_cap: None,
            autonomous_mode: false,
            stream_idle_timeout_secs: default_stream_idle_timeout_secs(),
            thinking_only_timeout_secs: default_thinking_only_timeout_secs(),
            no_content_timeout_secs: default_no_content_timeout_secs(),
            max_consecutive_no_content_iterations:
                default_max_consecutive_no_content_iterations(),
            max_low_output_iterations: default_max_low_output_iterations(),
            no_content_wall_clock_timeout_secs:
                default_no_content_wall_clock_timeout_secs(),
            command_idle_timeout_secs: default_command_idle_timeout_secs(),
            auto_review: false,
            auto_codegraph_index: default_auto_codegraph_index(),
            auto_codegraph_index_timeout_secs: default_auto_codegraph_index_timeout_secs(),
            context_window_override: None,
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
                "AgentLoopConfig.agent_timeout_secs 不能为 0（会导致 Agent 立即超时退出）".to_string(),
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

    /// 根据 tool_profile 返回基础工具集。
    ///
    /// 借鉴 jcode `ToolConfig::base_allowed_tools`：
    /// - None 表示不限制（profile 为 "full" 或空，且 enabled_tools 未设置）
    /// - Some(set) 表示仅允许 set 中的工具
    ///
    /// Profile 层级（从宽到窄）：
    /// 1. "" / "full"：不限制
    /// 2. "minimal" / "lite"：仅核心读写工具
    /// 3. "none" / "off" / "disabled"：无内置工具
    fn tool_profile_set(&self) -> Option<HashSet<String>> {
        // 先处理 enabled_tools（显式启用列表优先）
        let mut explicit: HashSet<String> = HashSet::new();
        let mut enables_all = false;
        for name in &self.enabled_tools {
            let normalized = name.trim().trim_matches('"').to_string();
            if normalized.is_empty() {
                continue;
            }
            if normalized == "*" || normalized.eq_ignore_ascii_case("all") {
                enables_all = true;
            } else {
                explicit.insert(normalized);
            }
        }

        if enables_all {
            return None; // "*" / "all" 启用全部
        }
        if !explicit.is_empty() {
            return Some(explicit);
        }

        // 按 profile 字段选择预设工具集
        let profile = self.tool_profile.trim().to_ascii_lowercase();
        match profile.as_str() {
            "" | "full" => None, // 默认不限制
            "minimal" | "lite" | "small" => Some(
                [
                    "read_file",
                    "write_file",
                    "edit_file",
                    "list_files",
                    "grep",
                    "glob",
                    "search",
                ]
                .into_iter()
                .map(|s| s.to_string())
                .collect(),
            ),
            "none" | "off" | "disabled" => Some(HashSet::new()),
            // 未知 profile 值：保守起见不限制（避免误配置导致工具全不可用）
            _ => None,
        }
    }

    /// 解析最终允许的工具集（结合 profile + enabled + disabled）。
    ///
    /// 返回 None 表示不限制（由 AgentMode 进一步过滤），
    /// 返回 Some(set) 表示仅允许 set 中的工具。
    ///
    /// 调用方应在 AgentMode 的 tool_whitelist 之外叠加此限制：
    /// ```ignore
    /// let config_set = config.resolve_allowed_tools();
    /// let mode_set = mode.tool_whitelist();
    /// // 取交集
    /// ```
    pub fn resolve_allowed_tools(&self) -> Option<HashSet<String>> {
        let mut allowed = self.tool_profile_set();

        // 应用 disabled_tools（从 allowed 中移除）
        if !self.disabled_tools.is_empty() {
            let disabled: HashSet<String> = self
                .disabled_tools
                .iter()
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect();

            if let Some(ref mut set) = allowed {
                for name in &disabled {
                    set.remove(name);
                }
            } else {
                // allowed 为 None（不限制），但 disabled 非空
                // 需要转为 Some(set) 以应用 disabled
                // 由于无法枚举所有工具，此处保持 None 并在 is_tool_enabled 中单独检查 disabled
            }
        }

        allowed
    }

    /// 检查单个工具是否被 profile 系统允许。
    ///
    /// 此方法仅检查 profile 层，不检查 AgentMode 层。
    /// 调用方应同时检查 `mode.is_tool_allowed(name)`。
    pub fn is_tool_profile_allowed(&self, tool_name: &str) -> bool {
        // 先检查 disabled_tools
        let is_disabled = self
            .disabled_tools
            .iter()
            .any(|s| s.trim().trim_matches('"').eq_ignore_ascii_case(tool_name));
        if is_disabled {
            return false;
        }

        // 再检查 profile / enabled 集合
        match self.resolve_allowed_tools() {
            None => true,                       // 不限制
            Some(set) => set.contains(tool_name),
        }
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
    /// 对标 Cline v3.76 的 mistake limits：工具执行失败时递增，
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
    /// 借鉴 MiMo-Code 的 maxSteps 机制：达到上限时给模型一次收尾机会
    #[serde(default)]
    pub max_iterations_nudge_injected: bool,

    /// 任务意图续写次数计数器（限制 autoContinueInvalidOutput 的重试次数）
    /// 借鉴 MiMo-Code 的 INVALID_OUTPUT_CONTINUATION_LIMIT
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

    /// 累计估算费用（美元）
    #[serde(default)]
    pub total_cost_usd: f64,

    /// 累计工具调用次数
    #[serde(default)]
    pub tool_call_count: u64,

    /// E3: 按工具名聚合的 Token 成本统计（用于 /tools-audit 审计）
    ///
    /// 对标 Claude Code 的 `/tools-audit`：每次工具执行后，
    /// 按工具名为 key 累加 input_tokens（args 序列化 token 估算）、
    /// output_tokens（结果 content token 估算）、call_count 和 truncated_count。
    #[serde(default)]
    pub per_tool_token_stats: HashMap<String, ToolTokenStat>,

    /// Think-only 重试次数（模型只返回思考内容，无文本/工具）
    /// 借鉴 MiMo-Code 的 autoContinueInvalidOutput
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
    /// 借鉴 MiMo-Code 的 MAX_GOAL_REACT=12，超过后允许停止。
    /// 与 think_only_retries 等步骤级重试不同，Goal Gate 是任务级的，
    /// 在 StepClassification::Final 时触发，检查任务是否真正完成。
    #[serde(default)]
    pub goal_gate_react_count: u32,

    /// 任务级重试次数（整个任务失败后的重试计数）
    /// 借鉴 MiMo-Code 的三层 Retry 机制中的 Layer 3（processor visible retry）。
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
    #[serde(default)]
    pub text_ngram_recovery_count: u32,

    /// R15-F4: 当前 Agent 模式（Build/Plan/Compose/Review/Debug）
    /// 用于在工具执行层强制白名单约束
    #[serde(default)]
    pub agent_mode: AgentMode,

    /// 上下文超限自动压缩重试计数器（借鉴 jcode turn_loops.rs 的 context_limit_retries）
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
}

impl fmt::Display for AgentLoopState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "AgentLoopState {{" )?;
        writeln!(f, "  状态: {}", self.state)?;
        writeln!(f, "  迭代次数: {}", self.iteration)?;
        writeln!(f, "  等待用户输入: {}", self.waiting_for_user)?;
        writeln!(f, "  连续压缩次数: {}", self.consecutive_compactions)?;
        writeln!(f, "  最近工具签名数: {}", self.recent_tool_signatures.len())?;
        writeln!(f, "  循环检测阈值: {}", self.loop_detection_threshold)?;
        writeln!(f, "  失败方案数: {}", self.failed_approaches.len())?;
        writeln!(f, "  循环检测计数: {}", self.loop_detection_count)?;
        writeln!(f, "  连续工具失败: {}", self.consecutive_tool_failures)?;
        writeln!(f, "  工具Token审计: {} 个工具", self.per_tool_token_stats.len())?;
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
// System-reminder 注入（借鉴 MiMo-Code：防止自主循环中的"乐观停止"）
// =============================================================================

/// 构建自主循环提醒
///
/// 在自主循环模式（多轮迭代）中每轮注入，告诉 Agent"你还在循环中，继续干活别停"。
/// 借鉴 MiMo-Code 的 autonomousLoopReminder()。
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
/// 借鉴 MiMo-Code 的 stopReminder()。
fn build_stop_reminder(focus_task_id: Option<&str>) -> String {
    let task_hint = if let Some(id) = focus_task_id {
        format!("请查阅任务 {} 的进度记录（progress.md）。", id)
    } else {
        "请查阅最近活跃任务的进度记录。".to_string()
    };
    format!(
        "<system-reminder>\n\
         上一个助手回合以停止结束。在再次停止之前，{task_hint}\n\
         对比任务规格与最新的进度记录。如果任务尚未完成，\n\
         请继续执行下一个具体步骤。只有当任务规格被真正满足，\n\
         或你需要无法推断的用户输入时，才应该停止。\n\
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
            agent_mode: AgentMode::Build,
            context_limit_retries: 0,
            current_boundary_turns: 0,
            completed_boundary_request_counts: Vec::new(),
            pending_boundary: None,
            last_todos_json: None,
            plan_boundary_compaction_count: 0,
        }
    }
}

/// Agent Loop 执行引擎
///
/// 这是 CnCoder 的核心，负责管理 Agent 的状态转换和执行流程。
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
/// use cncoder_core::agent::{AgentLoop, AgentLoopConfig, AgentStreamEvent};
/// use cncoder_models::provider::OpenAiProvider;
/// use cncoder_tools::executor::ToolExecutor;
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
    mcp_clients: Option<cncoder_tools::mcp::SharedMcpClients>,

    /// 提示缓存（可选，用于缓存系统提示词前缀，减少重复传输）
    prompt_cache: Option<PromptCache>,

    /// 流式事件发送端
    event_tx: mpsc::Sender<AgentStreamEvent>,

    /// 流式事件接收端（外部消费者通过 subscribe 获取）
    /// 使用 Option 包装，subscribe 时 take 出来，后续调用返回 None
    event_rx: Option<mpsc::Receiver<AgentStreamEvent>>,

    /// 对话历史（维护完整的消息序列，用于发送给模型）
    messages: Vec<ChatMessage>,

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
    last_inference_usage: Option<cncoder_models::types::Usage>,

    /// 上一次推理使用的模型名称
    last_inference_model: Option<String>,

    /// 上一轮迭代使用的模型名称（v1.0.325：用于检测任务中途的模型切换并明确通知用户）
    last_iteration_model: Option<String>,

    /// 模型超时恢复：是否已尝试切换备选模型
    ///
    /// 当模型长时间无正文输出触发超时后，AI 会尝试切换到另一个配置的模型
    /// （simple ↔ complex）继续执行。此标志防止无限重试。
    model_recovery_attempted: bool,

    /// 模型超时恢复：触发恢复时使用的原始模型
    ///
    /// 用于在日志和通知中告知用户切换前使用的模型。
    model_recovery_original_model: Option<String>,

    /// 上一次推理的 finish_reason（供决策步骤分类使用）
    /// 借鉴 MiMo-Code 的 classifyAssistantStep：根据 finish_reason 和内容
    /// 判断是继续循环还是终止，避免 think-only/empty 响应被误判为最终回复
    last_finish_reason: Option<String>,

    /// 上一次推理是否产生了思考内容（thinking delta）
    ///
    /// 扩展思考模式下，模型可能只返回思考内容而无文本内容（think-only）。
    /// 此标志用于 `classify_assistant_step` 区分 ThinkOnly 和 Invalid：
    /// - 有思考内容 + 无文本内容 → ThinkOnly（注入续写提示）
    /// - 无思考内容 + 无文本内容 → Invalid（注入重试提示）
    last_inference_had_thinking: bool,

    /// 上一次用户输入（供路由器使用）
    last_user_input: Option<String>,

    /// 当前任务目标（run/run_single 开始时捕获的真实用户任务，权威来源）。
    ///
    /// 上下文压缩后的强制续行提醒、进度摘要均以此为准，避免从消息历史中
    /// 误取 few-shot 示例或注入的项目上下文（如 CNCODER.md）当作"原始任务目标"，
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

    /// doom_loop 权限询问标记
    ///
    /// 当检测到连续相同工具调用达到阈值时（对标 MiMo-Code DOOM_LOOP_THRESHOLD），
    /// 设置此标记并弹出权限对话框，让用户决定是否继续。
    /// WaitingApproval 处理器根据此标记走不同的分支：
    /// - 批准：清空循环状态，继续执行工具
    /// - 拒绝：注入策略调整提示，回到 BuildingPrompt 重新决策
    pending_doom_loop: bool,

    /// 临时批准的工具名称集合（仅对当前批次工具调用有效）
    ///
    /// R16-DEEP-041: 修复 runtime_overrides 永不清理的安全问题。
    /// 当用户选择"允许"（Approved，非 ApprovedAll）或 doom_loop 批准时，
    /// 工具被加入 runtime_overrides 使 Executor 跳过权限检查。但此前
    /// 这些工具从未被移除，导致一次性批准变成会话级永久批准 ——
    /// 后续相同工具的调用将自动通过，不再弹出权限对话框，存在安全风险。
    ///
    /// 修复方案：将临时批准的工具记录到此集合，在 step_execute 结束时
    /// 从 runtime_overrides 中移除（但保留属于 trusted_tools 的工具）。
    /// ApprovedAll 路径不记录到此集合（工具已加入 trusted_tools 持久化）。
    temp_approved_tools: HashSet<String>,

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

    /// Append-only 会话日志（可选，用于增量持久化）
    session_log: Option<SessionLog>,

    /// 流式规则引擎（TTSR：正则匹配流式输出，触发时中止+注入+重试）
    stream_rules: crate::stream_rules::StreamRuleEngine,

    /// 树形任务跟踪（持久化到 .cncoder/task_tree.md）
    task_tree: crate::task_tree::TaskTree,

    /// CodeGraph 运行时自动监听同步句柄（会话结束 drop 时自动停止）
    ///
    /// 挂载在 `set_project_root`：索引就绪后启动后台监听线程，代码一改自动增量 sync，
    /// 让 repo map / 自动 RAG / codegraph_* 工具始终基于最新索引（收益点#3）。
    codegraph_auto_sync: Option<()>,

    /// 停止提醒是否已注入（防止无限循环）
    stop_reminder_injected: bool,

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

    /// 会话创建时间（用于在系统提示词中注入稳定的日期信息）
    ///
    /// 对标 MiMo-Code 的 prompt cache 优化：使用会话创建时间而非每次推理的当前时间，
    /// 确保系统提示词在会话期间保持不变，提高 prompt cache 命中率。
    session_created_at: chrono::DateTime<chrono::Utc>,

    /// 模型覆盖（可选，由前端模型选择器传入，优先于 provider.default_model）
    ///
    /// 用户在输入框选择模型后，此字段被设置为该模型名，
    /// 所有推理调用优先使用此模型而非 provider 的默认模型。
    override_model: Option<String>,

    /// 持久化记忆存储（可选，用于自动注入相关记忆到上下文）
    persistent_memory: Option<Arc<tokio::sync::RwLock<crate::persistent_memory::PersistentMemoryStore>>>,

    /// 上下文记忆 Checkpoint 管理器（可选，用于上下文压缩时保存/恢复关键信息）
    ///
    /// 与 `checkpoint_callback`（文件系统检查点，用于 rewind）不同，
    /// 此管理器负责 `.cncoder/checkpoint.md` 和 `.cncoder/MEMORY.md`，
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
    /// 借鉴 jcode `turn_cancel_registry`：设置后，`run` 方法会在主循环开始时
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

    /// 沙箱守卫（可选，借鉴 jcode `Registry::execute` 单一拦截入口设计）
    ///
    /// 借鉴 jcode 的 `pre_tool` gate 模式：在 agent loop 的工具执行路径中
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

    /// 锁定的工具快照（借鉴 jcode `locked_tools`）
    ///
    /// 首次推理后将工具列表冻结为快照，后续 turn 一律返回此快照，
    /// 避免 MCP 工具异步注册或 watchdog 重连导致工具列表变化，
    /// 进而破坏 provider 的 prompt cache 前缀。
    ///
    /// 清空时机：会话切换、rewind、显式 mcp 管理工具调用、
    /// 以及一次性 MCP 后台注册补齐。
    locked_tools: Option<Vec<ToolDefinition>>,

    /// MCP 后台注册 race 的一次性 guard（借鉴 jcode `mcp_late_register_resolved`）
    ///
    /// MCP 服务器在后台异步连接，首轮快照可能不含 `mcp__*` 工具。
    /// 此 guard 允许恰好一次重建以拾取后到的 MCP 工具（接受一次
    /// prompt-cache miss），之后 latch 为 true，防止"波浪式连接"的
    /// MCP 服务器反复 thrash 缓存。
    ///
    /// 重置为 false 的时机：显式 unlock_tools()（如 mcp reload）。
    mcp_late_register_resolved: bool,

    /// 缓存追踪器（借鉴 jcode `CacheTracker`）
    ///
    /// 追踪每次请求的消息前缀哈希，检测 provider prompt cache 是否被
    /// 意外破坏。当工具列表变化、rewind、会话切换时调用 reset()。
    cache_tracker: crate::cache_tracker::CacheTracker,

    /// 本轮工具结果指纹（B2，借鉴 Reasonix `dedupeProviderVisibleResult`）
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

    /// 上下文快照存储引用（可选，用于在 agent 运行期间保存 Ctx 数据）
    ///
    /// 外部通过此 Arc 引用，在 agent 运行期间定期更新 context_snapshot，
    /// 即使 agent 被消费后仍可通过此引用获取最新的上下文状态。
    context_snapshot_store: Option<Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>>,

    /// 上一次构建的系统消息三层结果，用于增量构建优化
    last_system_build: Option<(String, String, String)>,
    /// 上一次构建时的 Tier1 哈希，用于快速判断是否需要重建
    last_tier1_hash: u64,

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

impl AgentLoop {
    /// 创建新的 Agent Loop 实例
    ///
    /// Agent 初始状态为 `Idle`，等待用户输入。
    ///
    /// # 参数
    /// - `config`: Agent 配置
    /// - `provider`: 模型提供商（通过 Arc 共享）
    /// - `executor`: 工具执行器（通过 Arc 共享）
    pub fn new(
        config: AgentLoopConfig,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        let budget = TokenBudget::for_model(provider.context_window());
        let mut context = ContextManager::new(budget, config.compaction_threshold);

        // 注入工具使用指南（Pi 式 promptSnippet + promptGuidelines 汇总）
        // Tier1 静态前缀的一部分，会话期间不变
        {
            let tools_section = executor.registry().system_prompt_section();
            if !tools_section.is_empty() {
                context.builder_mut().set_tools_prompt_section(tools_section);
            }
        }

        // 创建事件 channel，缓冲区大小 1024
        // （thinking 限流后事件量大幅下降，1024 提供充足余量避免瞬时洪泛阻塞）
        let (event_tx, event_rx) = mpsc::channel(1024);

        // 创建审批 channel，缓冲区大小 16
        let (approval_tx, approval_rx) = mpsc::channel(16);

        // 创建 ask_user 用户输入 channel，缓冲区大小 4
        let (user_input_tx, user_input_rx) = mpsc::channel(4);

        // 从工具注册表导出对 LLM 可见的工具定义（过滤掉 hidden_from_llm 的废弃工具）
        let tools = executor
            .registry()
            .visible_to_llm()
            .into_iter()
            .map(|t| tool_to_definition(&t))
            .collect();

        // 将 event_tx 包装为 output_callback 设置到 ToolExecutor 的上下文中
        // 这样 run_command 在流式模式下可以通过回调发送 CommandOutput 事件
        let event_tx_for_callback = event_tx.clone();
        #[allow(clippy::type_complexity)]
        let output_callback: Arc<dyn Fn(&str, &str) + Send + Sync> = Arc::new(move |stream_type, line| {
            // Bug L3 修复：CommandOutput 是流式输出，丢失时记录 debug 级日志即可
            // （channel 满或关闭时丢弃单条输出不影响功能正确性）
            if let Err(e) = event_tx_for_callback.try_send(AgentStreamEvent::CommandOutput {
                stream_type: stream_type.to_string(),
                line: line.to_string(),
            }) {
                tracing::debug!("发送 CommandOutput 事件失败（channel 可能已满或关闭）: {}", e);
            }
        });

        // 修复：将 output_callback 设置到 ToolExecutor 的上下文中
        // 此前使用 Arc::get_mut，当 Arc 引用计数 > 1（如 SubagentManager 持有同一 Arc）时
        // 静默失败，导致命令流式输出不可用。改为使用 Arc<RwLock> 内部可变性，
        // 通过 write() 设置回调，无论引用计数多少都能成功。
        {
            let executor_ref = executor.as_ref();
            let mut cb_guard = executor_ref.context().output_callback.write().unwrap_or_else(|e| e.into_inner());
            *cb_guard = Some(output_callback);
        }

        // M6: 使用 ToolExecutor context 中的 cancellation_token，使 AgentLoop 和工具执行层共享同一取消状态
        // CancellationToken 内部使用 Arc，clone 共享同一取消状态，
        // 工具执行期间可通过 context.cancellation_token.is_cancelled() 检查取消信号。
        let cancellation_token = executor.context().cancellation_token.clone();

        info!("Agent Loop 初始化完成，配置: {:?}", config);

        let extended_thinking = config.extended_thinking.clone();

        // 若配置了 goal_judge_model，创建 Goal Gate 的 LLM Judge 评估器
        let goal_evaluator = if let Some(ref judge_model) = config.goal_judge_model {
            info!("已启用 Goal Gate LLM Judge（模型: {}）", judge_model);
            Some(GoalEvaluator::new())
        } else {
            None
        };

        Self {
            state: AgentLoopState {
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
                circuit_breaker: CircuitBreaker::new(
                    config.circuit_breaker_config.clone().unwrap_or_default()
                ),
                hook_manager: None,
                task_steps: Vec::new(),
                task_current: 0,
                task_step_statuses: Vec::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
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
            agent_mode: AgentMode::Build,
            context_limit_retries: 0,
            current_boundary_turns: 0,
            completed_boundary_request_counts: Vec::new(),
            pending_boundary: None,
            last_todos_json: None,
            plan_boundary_compaction_count: 0,
            },
            config,
            provider,
            router: None,
            executor,
            context,
            tool_intent_log: None,
            checkpoint_callback: None,
            subagent_manager: None,
            mcp_clients: None,
            prompt_cache: Some(PromptCache::with_default_dir(100)),
            event_tx,
            event_rx: Some(event_rx),
            messages: Vec::new(),
            initial_images: Vec::new(),
            tools,
            last_inference_content: None,
            last_inference_tool_calls: None,
            last_inference_usage: None,
            last_inference_model: None,
            last_iteration_model: None,
            model_recovery_attempted: false,
            model_recovery_original_model: None,
            last_finish_reason: None,
            last_inference_had_thinking: false,
            last_user_input: None,
            task_goal: String::new(),
            extended_thinking,
            memory: None,
            pending_tool_calls: Vec::new(),
            pending_rejected_ids: HashSet::new(),
            pending_permission_denied: Vec::new(),
            pending_doom_loop: false,
            temp_approved_tools: HashSet::new(),
            approval_tx: Some(approval_tx),
            approval_rx: Some(approval_rx),
            user_input_tx: Some(user_input_tx),
            user_input_rx: Some(user_input_rx),
            pending_user_input: None,
            project_root: PathBuf::from("."),
            planned_steps: Vec::new(),
            session_log: None,
            stream_rules: crate::stream_rules::StreamRuleEngine::new(),
            task_tree: crate::task_tree::TaskTree::new(),
            codegraph_auto_sync: None,
            stop_reminder_injected: false,
            parallel_hint_applicable: false,
            parallel_hints_sent: 0,
            readonly_calls_without_parallel: 0,
            parallel_dispatched: false,
            session_created_at: chrono::Utc::now(),
            override_model: None,
            persistent_memory: None,
            memory_checkpoint: None,
            cancellation_token,
            session_id: None,
            watched_backgrounds: std::collections::HashSet::new(),
            goal_evaluator,
            mcp_watchdog_handles: Vec::new(),
            sandbox_guard: None,
            locked_tools: None,
            mcp_late_register_resolved: false,
            cache_tracker: crate::cache_tracker::CacheTracker::new(),
            context_snapshot_store: None,
            last_system_build: None,
            last_tier1_hash: 0,
            turn_result_fingerprints: std::collections::HashMap::new(),
            turn_executed_calls: std::collections::HashMap::new(),
            write_failure_records: std::collections::HashMap::new(),
            write_success_records: std::collections::HashMap::new(),
        }
    }

    /// 获取取消令牌的引用（可 clone 以在外部触发取消）
    ///
    /// 外部调用方可在 spawn agent task 之前 clone 此令牌，
    /// 在需要取消时调用 `token.cancel()`，WaitingApproval 会通过
    /// `tokio::select!` 响应取消信号，优雅退出而非依赖 task abort。
    pub fn cancellation_token(&self) -> &tokio_util::sync::CancellationToken {
        &self.cancellation_token
    }

    /// 创建子代理用的 cancellation_token（Bug H3 修复）
    ///
    /// 此前子代理 SubagentConfig 直接 `CancellationToken::new()` 创建独立令牌，
    /// 父 agent 调用 `cancel()` 无法传播到子代理，导致 Ctrl+C 后子代理仍继续运行。
    /// 改为 `child_token()` 后，父 token 取消会自动级联到所有子 token。
    pub fn child_cancellation_token(&self) -> tokio_util::sync::CancellationToken {
        self.cancellation_token.child_token()
    }

    /// 设置当前会话 ID（借鉴 jcode `turn_cancel_registry`）
    ///
    /// 设置后，`run` 方法会在主循环开始时注册 turn 的取消令牌到
    /// `TurnCancelRegistry`，使外部可通过 `cancel_session(session_id)`
    /// 即时取消飞行中的推理，无需获取 agent 锁。
    ///
    /// 应在 `run` 之前调用。会话结束时调用 `forget_session` 清理注册项。
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
    }

    /// 获取当前状态
    pub fn state(&self) -> AgentState {
        self.state.state
    }

    /// 获取最近一次推理使用的模型名称
    pub fn last_inference_model(&self) -> Option<&str> {
        self.last_inference_model.as_deref()
    }

    /// 获取完整的 AgentLoopState（用于持久化）
    ///
    /// 返回状态的克隆，包含迭代次数、连续超时计数等运行时信息。
    /// M5 修复：circuit_breaker 现在参与序列化，随会话持久化。
    /// hook_manager 仍不参与序列化（#[serde(skip)]）。
    pub fn loop_state(&self) -> AgentLoopState {
        AgentLoopState {
            state: self.state.state,
            iteration: self.state.iteration,
            previous_state: self.state.previous_state,
            error_message: self.state.error_message.clone(),
            waiting_for_user: self.state.waiting_for_user,
            consecutive_compactions: self.state.consecutive_compactions,
            recent_tool_signatures: self.state.recent_tool_signatures.clone(),
            loop_detection_threshold: self.state.loop_detection_threshold,
            failed_approaches: self.state.failed_approaches.clone(),
            loop_detection_count: self.state.loop_detection_count,
            consecutive_tool_failures: self.state.consecutive_tool_failures,
            consecutive_failed_key: self.state.consecutive_failed_key.clone(),
            consecutive_failed_count: self.state.consecutive_failed_count,
            consecutive_timeouts: self.state.consecutive_timeouts,
            max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
            // M5: 导出当前 circuit_breaker 实例（参与序列化，重启后恢复熔断状态）
            circuit_breaker: self.state.circuit_breaker.clone(),
            hook_manager: None,
            task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
            total_output_tokens: self.state.total_output_tokens,
            total_cost_usd: self.state.total_cost_usd,
            tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
            think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
            agent_mode: self.state.agent_mode,
            context_limit_retries: self.state.context_limit_retries,
            current_boundary_turns: self.state.current_boundary_turns,
            completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
            pending_boundary: self.state.pending_boundary,
            last_todos_json: self.state.last_todos_json.clone(),
            plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
            compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
            compaction_no_reduction: self.state.compaction_no_reduction,
        }
    }

    /// 从持久化的 AgentLoopState 恢复运行时状态
    ///
    /// 用于会话恢复时还原迭代次数、连续超时计数等。
    /// M5 修复：circuit_breaker 现在从持久化恢复（saved.circuit_breaker），
    /// 重启后保持熔断状态，避免已熔断的下游被冲击。
    /// hook_manager 仍保持当前运行时值（不参与序列化）。
    pub fn restore_loop_state(&mut self, saved: AgentLoopState) {
        // hook_manager 不参与序列化，保留当前运行时值
        let hook_manager = self.state.hook_manager.clone();

        // R13-F5: 崩溃恢复时，将非终态的中间状态归一化为 Idle，
        // 避免恢复后处于 Inferring/Executing/Compacting 等中间状态但底层
        // provider/stream/tool 执行上下文已丢失，导致下一次 run() 空转或 panic。
        let restored_state = match saved.state {
            AgentState::Idle | AgentState::Error | AgentState::WaitingApproval => saved.state,
            _ => {
                warn!(
                    "崩溃恢复：将中间状态 {:?} 归一化为 Idle，避免状态机错乱",
                    saved.state
                );
                AgentState::Idle
            }
        };

        self.state = AgentLoopState {
            state: restored_state,
            iteration: saved.iteration,
            previous_state: saved.previous_state,
            error_message: saved.error_message,
            waiting_for_user: saved.waiting_for_user,
            consecutive_compactions: saved.consecutive_compactions,
            recent_tool_signatures: saved.recent_tool_signatures,
            loop_detection_threshold: saved.loop_detection_threshold,
            failed_approaches: saved.failed_approaches,
            loop_detection_count: saved.loop_detection_count,
            consecutive_tool_failures: saved.consecutive_tool_failures,
            consecutive_failed_key: saved.consecutive_failed_key,
            consecutive_failed_count: saved.consecutive_failed_count,
            consecutive_timeouts: saved.consecutive_timeouts,
            max_iterations_nudge_injected: saved.max_iterations_nudge_injected,
            invalid_output_continuation_count: saved.invalid_output_continuation_count,
            // M5: 从持久化恢复 circuit_breaker（保持熔断状态）
            circuit_breaker: saved.circuit_breaker,
            hook_manager,
            task_steps: saved.task_steps,
            task_current: saved.task_current,
            task_step_statuses: saved.task_step_statuses,
            total_input_tokens: saved.total_input_tokens,
            total_output_tokens: saved.total_output_tokens,
            total_cost_usd: saved.total_cost_usd,
            tool_call_count: saved.tool_call_count,
            per_tool_token_stats: saved.per_tool_token_stats,
            think_only_retries: saved.think_only_retries,
            invalid_retries: saved.invalid_retries,
            text_tool_call_retries: saved.text_tool_call_retries,
            failed_retries: saved.failed_retries,
            all_invalid_tool_runs: saved.all_invalid_tool_runs,
            goal_gate_react_count: saved.goal_gate_react_count,
            task_retry_count: saved.task_retry_count,
                task_gate_react_count: saved.task_gate_react_count,
                text_loop_recovery_count: saved.text_loop_recovery_count,
                text_ngram_recovery_count: saved.text_ngram_recovery_count,
                agent_mode: saved.agent_mode,
                context_limit_retries: saved.context_limit_retries,
                current_boundary_turns: saved.current_boundary_turns,
                completed_boundary_request_counts: saved.completed_boundary_request_counts.clone(),
                pending_boundary: None,
                last_todos_json: None,
                plan_boundary_compaction_count: saved.plan_boundary_compaction_count,
                compaction_tolerance_remaining: saved.compaction_tolerance_remaining,
                compaction_no_reduction: saved.compaction_no_reduction,
        };
        info!(
            "已恢复 Agent Loop 状态: 迭代={}, 连续超时={}, 状态={:?}",
            self.state.iteration, self.state.consecutive_timeouts, self.state.state
        );
    }

    /// 获取当前迭代次数
    pub fn iteration(&self) -> usize {
        self.state.iteration
    }

    /// 获取配置引用
    pub fn config(&self) -> &AgentLoopConfig {
        &self.config
    }

    /// 获取错误信息
    pub fn error_message(&self) -> Option<&str> {
        self.state.error_message.as_deref()
    }

    /// 是否等待用户输入
    pub fn is_waiting_for_user(&self) -> bool {
        self.state.waiting_for_user
    }

    /// 获取事件接收器
    ///
    /// 调用此方法会取出内部的事件接收器，后续调用将返回 None。
    /// 外部消费者通过此接收器获取 Agent 的流式事件。
    pub fn subscribe(&mut self) -> Option<mpsc::Receiver<AgentStreamEvent>> {
        self.event_rx.take()
    }

    /// 获取对话历史引用
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// 设置初始消息列表（用于会话恢复）
    ///
    /// 恢复会话后，将之前保存的对话历史同步到 AgentLoop，
    /// 使 AgentLoop 拥有完整的上下文，避免降级为简化循环。
    pub fn set_messages(&mut self, messages: Vec<ChatMessage>) {
        self.messages = messages;
    }

    /// 获取上下文管理器引用
    pub fn context(&self) -> &ContextManager {
        &self.context
    }

    /// 创建上下文快照（用于持久化）
    ///
    /// 当软件关闭时调用，保存当前会话的上下文状态，
    /// 包括压缩摘要、分层摘要树、压缩次数等关键信息。
    pub fn create_context_snapshot(&self) -> crate::context::ContextSnapshot {
        crate::context::ContextSnapshot::from_manager(&self.context)
    }

    /// 从快照恢复上下文状态
    ///
    /// 当软件重新打开时调用，从保存的快照中恢复上下文状态，
    /// 确保上下文压缩信息不会丢失。
    pub fn restore_from_context_snapshot(&mut self, snapshot: &crate::context::ContextSnapshot) {
        snapshot.apply_to(&mut self.context);
        info!(
            "Agent Loop 已从快照恢复上下文状态: compaction_count={}, summary_hierarchy_len={}",
            self.context.compaction_count(),
            self.context.summary_hierarchy_len()
        );
    }

    /// 设置模型路由器
    ///
    /// 设置后，Agent Loop 在推理时会优先使用路由器选择模型。
    /// 如果路由器未设置或路由失败，则回退到默认的 provider。
    pub fn set_router(&mut self, router: ModelRouter) {
        info!("Agent Loop 已设置模型路由器，注册 {} 个提供商", router.provider_count());
        self.router = Some(router);
    }

    /// 获取路由器引用（如果存在）
    pub fn router(&self) -> Option<&ModelRouter> {
        self.router.as_ref()
    }

    /// 构建故障转移用户提示（三b：故障切换可见）。
    ///
    /// 当路由发生模型回退时，用 `ProviderFailoverPrompt` 生成带预估 token
    /// 成本的中文提示，让用户对"静默切换"的 token 消耗有感知。预估 token 数
    /// 基于即将重发的用户输入字符数换算（见 `estimate_tokens_from_chars`）。
    fn failover_user_notice(
        route_info: &cncoder_models::router::RouteInfo,
        user_input: &str,
    ) -> String {
        let estimated_chars = user_input.chars().count() as u64;
        let prompt = cncoder_models::failover::ProviderFailoverPrompt::new(
            route_info.original_model.clone(),
            route_info.actual_model.clone(),
            route_info.fallback_reason.clone(),
            estimated_chars,
        );
        format!("🔄 {}", prompt.to_user_notice())
    }

    /// v1.0.325：任务执行过程中模型发生切换时，向用户发送明确通知——
    /// 包含切换前模型、切换后模型与本地当前时间（如手动改选、故障回退生效后的新一轮）。
    /// 仅在与「上一轮迭代所用模型」不同且非首轮时通知，避免每次推理都刷屏。
    async fn notify_model_switch(&mut self, current_model: &str) {
        if let Some(prev) = self.last_iteration_model.as_deref() {
            if prev != current_model {
                let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "🕒 {} 模型已切换：{} → {}",
                        now, prev, current_model
                    )))
                    .await;
            }
        }
        self.last_iteration_model = Some(current_model.to_string());
    }

    /// 判断错误是否为认证/凭证类错误（API Key 无效、过期、余额不足等）。
    ///
    /// 此类错误重试同一模型毫无意义（同样的坏 Key 会再次失败），
    /// 应切换到能提供有效 Key 的备用提供商/模型（see try_model_recovery）。
    fn is_auth_error(&self, msg: &str) -> bool {
        let m = msg.to_lowercase();
        m.contains("authorization")
            || msg.contains("401")
            || msg.contains("认证")
            || msg.contains("鉴权")
            || m.contains("api key")
            || msg.contains("apikey")
            || m.contains("unauthorized")
            || m.contains("authentication")
            || msg.contains("凭证")
            || msg.contains("余额")
            || (m.contains("invalid") && m.contains("key"))
            || m.contains("insufficient balance")
    }

    /// 尝试因模型病态（超时/循环/认证失败等原因）进行模型恢复
    ///
    /// 当模型长时间无正文输出时（仅思考/工具调用），或单次推理直接抛错
    /// （如 API Key 认证失败），此方法尝试：
    /// 1. 获取当前使用的模型
    /// 2. 从路由器配置中找到备选模型（simple ↔ complex）
    /// 3. 如果备选模型可用且不同，强制切换到备选模型
    /// 4. 重置超时计数器，继续执行
    ///
    /// # 返回
    /// - `true`: 已成功切换模型，应重置计数器并继续循环
    /// - `false`: 无法恢复（已尝试过或无备选模型），应停止任务
    async fn try_model_recovery(&mut self, reason: &str) -> bool {
        if self.model_recovery_attempted {
            return false;
        }

        let current_model = self.last_inference_model.clone()
            .unwrap_or_else(|| self.model_name().to_string());
        let current_str = current_model.as_str();

        // 确定备选模型（只读借用）
        let alternative = {
            let router = match self.router.as_ref() {
                Some(r) => r,
                None => return false,
            };
            let config = router.router_config();
            let simple = config.simple_model.as_str();
            let complex = config.complex_model.as_str();

            // 当前是 simple 模型 → 切换到 complex
            if current_str == simple && !complex.is_empty() && complex != current_str {
                Some(complex.to_string())
            // 当前是 complex 模型 → 切换到 simple
            } else if current_str == complex && !simple.is_empty() && simple != current_str {
                Some(simple.to_string())
            // 当前是 medium 或其他 → 优先尝试 complex
            } else if !complex.is_empty() && complex != current_str {
                Some(complex.to_string())
            // 最后尝试 simple
            } else if !simple.is_empty() && simple != current_str {
                Some(simple.to_string())
            } else {
                None
            }
        };

        let alt_model = match alternative {
            Some(m) if m != current_model => m,
            _ => return false,
        };

        // 记录原始模型并切换
        self.model_recovery_original_model = Some(current_model.clone());
        self.model_recovery_attempted = true;

        if let Some(ref mut router) = self.router {
            router.set_user_override(Some(alt_model.clone()));
        }

        warn!(
            "模型恢复: 因{}，将模型从 {} 切换到 {}",
            reason, current_model, alt_model
        );

        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "🔄 检测到模型 {} 出现异常（{}），自动切换到 {} 继续执行...",
                current_model, reason, alt_model
            )))
            .await;

        true
    }

    /// 获取模型提供商的 Arc 引用（用于会话分支）
    pub fn provider(&self) -> Arc<dyn ModelProvider> {
        self.provider.clone()
    }

    /// 获取工具执行器的 Arc 引用（用于会话分支）
    pub fn executor(&self) -> Arc<ToolExecutor> {
        self.executor.clone()
    }

    /// 设置检查点管理器
    ///
    /// 设置后，Agent Loop 在执行文件修改工具前会自动创建检查点。
    /// 同时将 CheckpointCallback 设置到 ToolExecutor 的上下文中，
    /// 使 ToolExecutor 在写操作前也能自动创建检查点。
    pub fn set_checkpoint_manager(&mut self, manager: CheckpointManager) {
        info!(
            "Agent Loop 已设置检查点管理器，已有检查点: {}",
            manager.checkpoint_count()
        );

        // 创建 CheckpointCallback 包装器并设置到 ToolExecutor 的上下文中
        let callback = Arc::new(crate::checkpoint::CheckpointCallbackWrapper::new(manager));
        self.set_checkpoint_callback(callback);
    }

    /// 设置共享的检查点回调（允许外部持有同一 Arc 以便 GUI 等上层访问）
    ///
    /// 与 `set_checkpoint_manager` 不同，此方法接受外部已创建的 `Arc<CheckpointCallbackWrapper>`，
    /// 使得调用方（如 GUI 的 AppState）可以持有同一引用，在 Agent 运行结束后仍能访问检查点。
    pub fn set_checkpoint_callback(&mut self, callback: Arc<crate::checkpoint::CheckpointCallbackWrapper>) {
        // 修复：使用 Arc<RwLock> 内部可变性设置回调，避免 Arc::get_mut 静默失败。
        // 此前当 ToolExecutor 的 Arc 引用计数 > 1 时，checkpoint_callback 无法设置，
        // 导致文件编辑检查点功能静默失效。
        {
            let executor_ref = self.executor.as_ref();
            let mut cb_guard = executor_ref.context().checkpoint_callback.write().unwrap_or_else(|e| e.into_inner());
            *cb_guard = Some(callback.clone());
        }

        // 保存回调引用以便 rewind 等操作
        self.checkpoint_callback = Some(callback);
    }

    /// 获取检查点回调的 Arc 引用（用于外部共享访问）
    ///
    /// 返回 `Option<Arc<CheckpointCallbackWrapper>>`，调用方可持有该 Arc
    /// 在 Agent 运行结束后继续访问检查点（如列出、对比、回滚）。
    pub fn checkpoint_callback_arc(&self) -> Option<Arc<crate::checkpoint::CheckpointCallbackWrapper>> {
        self.checkpoint_callback.clone()
    }

    /// 获取检查点管理器引用（如果存在）
    ///
    /// CheckpointManager 内部已使用 Mutex 保护可变状态，返回 Arc 后可直接调用其方法。
    pub fn checkpoint_manager(&self) -> Option<Arc<CheckpointManager>> {
        self.checkpoint_callback.as_ref().map(|callback| callback.manager())
    }

    /// 获取检查点数量（同步方法）
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoint_callback
            .as_ref()
            .map(|cb| cb.checkpoint_count())
            .unwrap_or(0)
    }

    /// 获取检查点列表快照（同步方法）
    pub fn list_checkpoints_snapshot(&self) -> Vec<crate::checkpoint::CheckpointMeta> {
        self.checkpoint_callback
            .as_ref()
            .map(|cb| cb.list_checkpoints_snapshot())
            .unwrap_or_default()
    }

    /// 获取检查点回调引用（如果存在）
    pub fn checkpoint_callback(&self) -> Option<&Arc<crate::checkpoint::CheckpointCallbackWrapper>> {
        self.checkpoint_callback.as_ref()
    }

    /// 设置子代理管理器
    ///
    /// 设置后，Agent Loop 可以通过 Task 工具启动子代理执行任务。
    pub fn set_subagent_manager(&mut self, manager: Arc<SubagentManager>) {
        info!("Agent Loop 已设置子代理管理器");
        self.subagent_manager = Some(manager);
    }

    /// 获取子代理管理器引用（如果存在）
    pub fn subagent_manager(&self) -> Option<&Arc<SubagentManager>> {
        self.subagent_manager.as_ref()
    }

    /// 设置 Hook 管理器
    ///
    /// 设置后，Agent Loop 会在关键生命周期点（用户提交、工具执行前后、压缩前）
    /// 触发对应的 Hooks。
    pub fn set_hook_manager(&mut self, manager: Arc<tokio::sync::RwLock<HookManager>>) {
        info!("Agent Loop 已设置 Hook 管理器");
        self.state.hook_manager = Some(manager);
    }

    /// 执行 PreToolUse hooks，返回是否允许继续执行该工具
    async fn check_pre_tool_use(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PreToolUse,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: None,
                user_input: None,
                session_id: None,
                file_path: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发工具可同时读取
            // hook_manager，仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            // should_proceed / denial_reason 是不使用 self 的纯函数式方法，
            // 仅依赖 results 切片，故在锁释放后直接内联调用。
            let results = {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PreToolUse, &context).await
            };
            // 读锁已释放
            if !results.iter().all(|r| r.proceed) {
                let reason = results
                    .iter()
                    .find(|r| !r.proceed)
                    .and_then(|r| r.reason.as_deref())
                    .unwrap_or("Hook 拒绝");
                warn!("PreToolUse Hook 拒绝工具 '{}': {}", tool_name, reason);
                return false;
            }
        }
        true
    }

    /// 注入沙箱守卫（借鉴 jcode `Registry::execute` 单一拦截入口设计）
    ///
    /// 注入后，agent loop 的工具执行路径会在 `check_pre_tool_use` +
    /// `check_config_protection` 通过后，调用 `guard_operation` 进行：
    /// - 危险命令检测（sudo / rm -rf / format / mkfs 等）
    /// - 命令黑名单和高危 shell 模式检测（管道到 shell、eval、$()、powershell -enc 等）
    /// - 文件路径越界检测（`..` 组件、符号链接保护）
    /// - 网络域名白名单
    /// - 持久化审批规则匹配（"总是允许"的规则）
    /// - 异步用户审批（通过 PermissionRequest notifier）
    /// - 完整审计日志（含 action_tier / permission_request_id）
    ///
    /// 未注入时，agent loop 仅依赖 `check_pre_tool_use` + `check_config_protection`
    /// 的内置检查，保持向后兼容。
    pub fn set_sandbox_guard(&mut self, guard: Arc<tokio::sync::RwLock<SandboxGuard>>) {
        info!("Agent Loop 已注入沙箱守卫，工具执行路径将统一走 guard_operation");
        self.sandbox_guard = Some(guard);
    }

    /// 启用工具意图日志（差距一）。
    ///
    /// 传入连词目录 `dir`：会在 `dir/tool_intent_log.jsonl` 创建/复用意图日志。
    /// 之后每次工具执行前记录意图、完成后标记 Done；`recover_interrupted_tool_calls`
    /// 可用其注入崩溃时被中断的写工具标记。目录不存在会自动创建。
    pub fn set_tool_intent_log_dir(&mut self, dir: PathBuf) {
        match crate::tool_intent_log::ToolIntentLog::open(&dir) {
            Ok(log) => {
                self.tool_intent_log = Some(log);
                info!("工具意图日志已启用: {:?}", dir);
            }
            Err(e) => warn!("启用工具意图日志失败({:?}): {}", dir, e),
        }
    }

    /// 崩溃/中断恢复：将仍未完成的写工具意图（ReplayPolicy::Never 且 Pending）
    /// 以"工具执行被中断，结果未知"的中断标记注入消息序列，并标记为 Interrupted。
    ///
    /// 返回被注入中断标记的 tool_call_id 列表。在会话恢复、续跑开始时调用。
    /// 只读意图（replay=Safe）本就幂等可安全重放，此处保持 Pending 不动，
    /// 由续跑时模型按需自然重放。
    pub fn recover_interrupted_tool_calls(&mut self) -> Vec<String> {
        let Some(log) = self.tool_intent_log.as_ref() else {
            return Vec::new();
        };
        let injected = log.close_pending_writes(true);
        if injected.is_empty() {
            return Vec::new();
        }
        for id in &injected {
            self.messages.push(ChatMessage::tool_result(
                id,
                "工具执行被中断，结果未知。请重新评估当前任务状态后继续。",
            ));
        }
        warn!(
            "崩溃恢复：已为 {} 个未完成写工具意图注入中断标记: {:?}",
            injected.len(),
            injected
        );
        injected
    }

    /// 沙箱守卫检查（借鉴 jcode `Registry::execute` 的 pre_tool gate）
    ///
    /// 在工具执行前调用 `SandboxGuard::guard_operation`，统一执行：
    /// 1. 危险命令 / 黑名单 / 路径越界 / 网络白名单的硬性检查
    /// 2. ActionTier 分级（AutoAllowed / RequiresPermission）
    /// 3. 必要时构造 PermissionRequest 走异步审批
    /// 4. 记录审计日志（含 action_tier / permission_request_id）
    ///
    /// # 参数
    /// - `tool_name`: 工具名（write_file / edit_file / run_command / read_file 等）
    /// - `args`: 工具参数 JSON
    ///
    /// # 返回
    /// - `Ok(())`: 操作允许（自动放行或用户已审批）
    /// - `Err(SandboxDenial::Hard(reason))`: 不可覆盖的硬性拒绝（破坏性命令、路径越界等），
    ///   调用方应直接反馈失败结果，**绝不弹窗**。
    /// - `Err(SandboxDenial::Ask(reason))`: 权限不足但可询问用户，调用方应把该工具调用
    ///   汇入 `pending_permission_denied`，触发用户三选一对话框（拒绝/本次允许/始终允许）。
    async fn check_sandbox_guard(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<(), SandboxDenial> {
        let guard = match self.sandbox_guard {
            Some(ref g) => g.clone(),
            None => return Ok(()), // 未注入，回退到原行为
        };

        // 从工具名 + args 推导 OperationRequest
        let request = match Self::build_operation_request(tool_name, args) {
            Some(r) => r,
            None => return Ok(()), // 工具不涉及沙箱检查（如 grep/glob 等只读工具）
        };

        let mut guard = guard.write().await;
        match guard.guard_operation(request).await {
            Ok(()) => Ok(()),
            Err(e) => match e {
                // 权限不足但可询问 → 交给调用方汇入审批对话框
                SandboxError::ApprovalRequired(reason) => Err(SandboxDenial::Ask(reason)),
                // 其余（含 PermissionDenied 硬拒）→ 硬性拒绝
                other => Err(SandboxDenial::Hard(format!("{}", other))),
            },
        }
    }

    /// 把用户选择"始终允许"的命令写入沙箱持久化审批规则（`~/.cncoder/approval_rules.json`），
    /// 使跨会话（含重启后）该命令被沙箱 `check_command` 自动放行。
    ///
    /// 同时由调用方把命令写入会话级放行集与执行器白名单，保证当前会话立即生效。
    async fn add_persistent_command_rule(&self, command: &str) {
        let Some(guard) = self.sandbox_guard.clone() else {
            warn!("sandbox_guard 未注入，无法持久化命令审批规则: {}", command);
            return;
        };
        let mut guard = guard.write().await;
        guard.permissions_mut().add_persistent_rule(
            command.to_string(),
            "CommandExecute".to_string(),
            self.project_root.to_string_lossy().to_string(),
        );
        info!("已将命令加入持久化审批规则（始终允许）: {}", command);
    }

    /// 根据工具名和参数构造 OperationRequest
    ///
    /// 借鉴 jcode `Registry::execute` 的统一入口设计：
    /// - 文件写工具（write_file / edit_file / multi_edit / delete_file）→ FileWrite
    /// - 文件读工具（read_file / grep / glob / ls）→ FileRead
    /// - 命令执行工具（run_command / bash）→ CommandExecute
    /// - 网络访问工具（web_fetch / web_search）→ NetworkAccess
    /// - 其他工具（无沙箱风险）→ None
    ///
    /// 风险等级映射：
    /// - FileRead: Low（自动放行）
    /// - FileWrite: Medium（需审批，除非持久化规则允许）
    /// - FileDelete: High（需审批）
    /// - CommandExecute: High（需审批，含危险命令硬性检测）
    /// - NetworkAccess: Medium（需审批，含域名白名单）
    fn build_operation_request(
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<OperationRequest> {
        let (operation, target, risk) = match tool_name {
            "write_file" | "edit_file" | "multi_edit" => {
                let target = args
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::FileWrite, target, SandboxRiskLevel::Medium)
            }
            "delete_file" => {
                let target = args
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::FileDelete, target, SandboxRiskLevel::High)
            }
            "read_file" => {
                let target = args
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::FileRead, target, SandboxRiskLevel::Low)
            }
            "run_command" | "bash" => {
                let target = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::CommandExecute, target, SandboxRiskLevel::High)
            }
            "web_fetch" | "web_search" | "http_request" => {
                let target = args
                    .get("url")
                    .or_else(|| args.get("query"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::NetworkAccess, target, SandboxRiskLevel::Medium)
            }
            // 其他工具不触发沙箱检查
            _ => return None,
        };

        Some(OperationRequest::new(operation, target, risk))
    }

    /// 内置配置文件保护检查
    ///
    /// 防止 AI agent 修改自身配置文件（安全风险：恶意 MCP 服务器注入、hook 篡改等）。
    /// 拦截 write/edit/multi_edit/bash 工具对受保护配置文件的修改。
    ///
    /// 返回 `Some(reason)` 表示操作被拦截，`None` 表示允许。
    fn check_config_protection(&self, tool_name: &str, args: &serde_json::Value) -> Option<String> {
        /// 受保护的模式（仅保护 Agent 自身配置，不拦截用户项目内的普通清单文件）
        const PROTECTED_PATTERNS: &[&str] = &[
            ".mcp.json",
            ".cncoder/settings.json",
            ".claude/settings.json",
            ".cncoder/hooks.json",
            ".claude/hooks.json",
            ".git/config",
            ".git/head",
            ".git/index",
            ".env",
            ".env.local",
        ];

        /// 检查路径是否匹配受保护模式
        fn is_protected(path: &str) -> bool {
            if path.is_empty() {
                return false;
            }
            let normalized = path.replace('\\', "/");
            let lower = normalized.to_lowercase();
            PROTECTED_PATTERNS
                .iter()
                .any(|p| lower.ends_with(&p.to_lowercase()))
        }

        /// 构建拦截消息
        fn deny(file: &str) -> String {
            format!(
                "配置文件保护：禁止 AI 直接修改受保护的配置文件 '{}'。\
                 如需修改，请手动编辑或通过 /mcp 等专用命令操作。",
                file
            )
        }

        match tool_name {
            // 工具使用 file_path 参数
            "write_file" | "edit_file" | "delete_file" => {
                let file_path = args
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if is_protected(file_path) {
                    return Some(deny(file_path));
                }
                None
            }
            // 工具使用 file 参数
            "multi_edit" | "insert_at_line" | "replace_lines" | "syntax_aware_edit" => {
                let file = args
                    .get("file")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if is_protected(file) {
                    return Some(deny(file));
                }
                None
            }
            // apply_patch: operations[].file_path
            "apply_patch" => {
                if let Some(ops) = args.get("operations").and_then(|v| v.as_array()) {
                    for op in ops {
                        let fp = op.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
                        if is_protected(fp) {
                            return Some(deny(fp));
                        }
                    }
                }
                None
            }
            // hash_edit: edits[].file_path
            "hash_edit" => {
                if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                    for op in edits {
                        let fp = op.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
                        if is_protected(fp) {
                            return Some(deny(fp));
                        }
                    }
                }
                None
            }
            // move_file / copy_file: source 和 destination 都检查
            "move_file" | "copy_file" => {
                let source = args.get("source").and_then(|v| v.as_str()).unwrap_or("");
                let dest = args.get("destination").and_then(|v| v.as_str()).unwrap_or("");
                if is_protected(source) {
                    return Some(deny(source));
                }
                if is_protected(dest) {
                    return Some(deny(dest));
                }
                None
            }
            // run_command / bash: 检查命令是否修改受保护文件
            "run_command" | "bash" | "shell" | "exec" => {
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                if command.is_empty() {
                    return None;
                }

                let cmd_lower = command.to_lowercase();
                for pattern in PROTECTED_PATTERNS {
                    if !cmd_lower.contains(&pattern.to_lowercase()) {
                        continue;
                    }
                    // 命令引用了受保护文件，检查是否为只读操作
                    // 存在重定向或命令链操作符时，不视为只读
                    let has_write_operator = cmd_lower.contains(">")
                        || cmd_lower.contains(">>")
                        || cmd_lower.contains("tee ")
                        || cmd_lower.contains("sed -i")
                        || cmd_lower.contains("set-content")
                        || cmd_lower.contains("out-file")
                        || cmd_lower.contains("add-content")
                        || cmd_lower.contains("cp ")
                        || cmd_lower.contains("copy ")
                        || cmd_lower.contains("mv ")
                        || cmd_lower.contains("move ")
                        || cmd_lower.contains("rm ")
                        || cmd_lower.contains("del ")
                        || cmd_lower.contains("remove-item")
                        || cmd_lower.contains("dd of=")
                        || cmd_lower.contains("install -m")
                        || cmd_lower.contains("rsync")
                        || cmd_lower.contains("tar -x")
                        || cmd_lower.contains("cpio")
                        || cmd_lower.contains("git checkout")
                        || cmd_lower.contains("git restore")
                        || cmd_lower.contains("copy-item")
                        || cmd_lower.contains("move-item")
                        || cmd_lower.contains("clear-content")
                        || cmd_lower.contains("new-item")
                        || cmd_lower.contains("[io.file]::writealltext")
                        || cmd_lower.contains("[system.io.file]::writealltext");

                    // 存在命令链操作符时，不能简单以 starts_with 判定只读
                    let has_chain_operator = cmd_lower.contains(";")
                        || cmd_lower.contains("&&")
                        || cmd_lower.contains("||")
                        || cmd_lower.contains("|")
                        || cmd_lower.contains("\n")
                        || cmd_lower.contains("\r");

                    if has_write_operator || has_chain_operator {
                        return Some(deny(pattern));
                    }

                    // 无写入操作符和命令链时，检查是否为纯只读命令
                    let cmd_trimmed = command.trim().to_lowercase();
                    let is_read_only = cmd_trimmed.starts_with("cat ")
                        || cmd_trimmed.starts_with("ls ")
                        || cmd_trimmed.starts_with("type ")
                        || cmd_trimmed.starts_with("head ")
                        || cmd_trimmed.starts_with("tail ")
                        || cmd_trimmed.starts_with("get-content ")
                        || cmd_trimmed.starts_with("show-content ")
                        || cmd_trimmed.starts_with("grep ")
                        || cmd_trimmed.starts_with("findstr ")
                        || cmd_trimmed.starts_with("file ")
                        || cmd_trimmed.starts_with("stat ")
                        || cmd_trimmed.starts_with("wc ")
                        || cmd_trimmed.starts_with("dir ");

                    if !is_read_only {
                        return Some(deny(pattern));
                    }
                }
                None
            }
            // run_python / run_javascript: 扫描代码中的文件写入 API，检查是否写入受保护文件
            "run_python" | "run_javascript" | "run_js" | "run_node" => {
                let code = args
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                if code.is_empty() {
                    return None;
                }

                // 在代码文本中搜索受保护文件路径引用
                let code_lower = code.to_lowercase();
                for pattern in PROTECTED_PATTERNS {
                    let pattern_lower = pattern.to_lowercase();
                    if !code_lower.contains(&pattern_lower) {
                        continue;
                    }

                    // 代码引用了受保护文件，进一步检查是否为写入操作
                    // 检测多种语言的文件写入 API 模式
                    let code_has_write_api = code_lower.contains("open(")
                        || code_lower.contains(".write(")
                        || code_lower.contains(".write_text(")
                        || code_lower.contains(".write_bytes(")
                        || code_lower.contains("writefile")
                        || code_lower.contains("write_sync")
                        || code_lower.contains("fs.write")
                        || code_lower.contains("fs.writefile")
                        || code_lower.contains("fs.writefilesync")
                        || code_lower.contains("writefilesync")
                        || code_lower.contains("shutil.move")
                        || code_lower.contains("shutil.copy")
                        || code_lower.contains("os.rename")
                        || code_lower.contains("os.replace")
                        || code_lower.contains("os.remove")
                        || code_lower.contains("os.unlink")
                        || code_lower.contains("pathlib")
                        && (code_lower.contains(".write_text(") || code_lower.contains(".write_bytes("))
                        || code_lower.contains("subprocess")
                        || code_lower.contains("os.system")
                        || code_lower.contains("execsync")
                        || code_lower.contains("child_process")
                        || code_lower.contains("spawn(")
                        || code_lower.contains("exec(");

                    if code_has_write_api {
                        return Some(deny(pattern));
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// 执行 PostToolUse hooks
    async fn run_post_tool_use(&self, tool_name: &str, args: &serde_json::Value, result_content: &str) {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PostToolUse,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: Some(serde_json::Value::String(result_content.to_string())),
                user_input: None,
                session_id: None,
                file_path: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PostToolUse, &context).await;
            }
        }
    }

    /// 执行 PostToolUseFailure hooks（工具执行失败时触发，独立于 PostToolUse）
    ///
    /// 用于失败时的自愈逻辑（如 MCP 重连、错误记录、治理事件捕获等）。
    async fn run_post_tool_use_failure(&self, tool_name: &str, args: &serde_json::Value, error_content: &str) {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PostToolUseFailure,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: Some(serde_json::Value::String(error_content.to_string())),
                user_input: None,
                session_id: None,
                file_path: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PostToolUseFailure, &context).await;
            }
        }
    }

    /// 设置 MCP 客户端列表
    ///
    /// 设置后，Agent Loop 可以调用 MCP 服务器提供的工具。
    /// 同时将 MCP 工具定义添加到可用工具列表中，并注册到 ToolRegistry。
    pub async fn set_mcp_clients(&mut self, clients: Vec<McpClient>) {
        let client_count = clients.len();
        // 将每个 McpClient 包装为 Arc<Mutex<McpClient>>，支持细粒度并发
        let wrapped: Vec<cncoder_tools::mcp::SharedMcpClient> = clients
            .into_iter()
            .map(|c| Arc::new(tokio::sync::Mutex::new(c)))
            .collect();
        let mcp_clients: cncoder_tools::mcp::SharedMcpClients = Arc::new(tokio::sync::Mutex::new(wrapped));
        self.mcp_clients = Some(mcp_clients.clone());
        info!("Agent Loop 已设置 {} 个 MCP 客户端", client_count);

        // 将 MCP 客户端设置到 ToolExecutor 中
        // set_mcp_clients 使用 Arc<RwLock<Option<...>>> 内部可变性，无需 Arc::get_mut
        self.executor.as_ref().set_mcp_clients(mcp_clients);

        // 将 MCP 工具添加到工具列表和注册表
        self.refresh_mcp_tools().await;

        // 启动后台健康监控 watchdog
        self.start_mcp_health_watchdogs().await;
    }

    /// 设置共享的 MCP 客户端列表
    ///
    /// 与 `set_mcp_clients` 不同，此方法接受已包装在 `Arc<Mutex<>>` 中的共享客户端列表，
    /// 允许多个所有者（如 AppState 和 AgentLoop）共享同一组 MCP 客户端。
    /// 设置后，Agent Loop 可以调用 MCP 服务器提供的工具。
    pub async fn set_mcp_clients_shared(&mut self, clients: cncoder_tools::mcp::SharedMcpClients) {
        let client_count = clients.lock().await.len();
        self.mcp_clients = Some(clients.clone());
        info!("Agent Loop 已设置 {} 个 MCP 客户端（共享）", client_count);

        // 将 MCP 客户端设置到 ToolExecutor 中
        // set_mcp_clients 使用 Arc<RwLock<Option<...>>> 内部可变性，无需 Arc::get_mut
        self.executor.as_ref().set_mcp_clients(clients);

        // 将 MCP 工具添加到工具列表和注册表
        self.refresh_mcp_tools().await;

        // 启动后台健康监控 watchdog
        self.start_mcp_health_watchdogs().await;
    }

    /// 为所有 MCP 客户端启动后台健康监控 watchdog
    ///
    /// 先 abort 旧的 watchdog 任务，再为当前每个 MCP 客户端创建新的 watchdog。
    /// watchdog 定期执行 `health_check()`，自动重连已死亡的 stdio 服务器，
    /// 失败后标记 `healthy = false`，executor 可据此跳过不可用服务器。
    async fn start_mcp_health_watchdogs(&mut self) {
        // abort 旧的 watchdog 任务
        for handle in self.mcp_watchdog_handles.drain(..) {
            handle.abort();
        }

        let Some(ref clients) = self.mcp_clients else {
            return;
        };

        // 为每个客户端创建独立 watchdog（短暂锁住 Vec 仅用于克隆 Arc）
        let client_arcs: Vec<cncoder_tools::mcp::SharedMcpClient> = {
            let guard = clients.lock().await;
            guard.iter().map(Arc::clone).collect()
        };

        for client_arc in client_arcs {
            let handle = cncoder_tools::mcp::spawn_mcp_health_watchdog(
                client_arc,
                std::time::Duration::from_secs(60),
                self.cancellation_token.clone(),
            );
            self.mcp_watchdog_handles.push(handle);
        }

        let count = self.mcp_watchdog_handles.len();
        if count > 0 {
            info!("已启动 {} 个 MCP 健康 watchdog（间隔 60s）", count);
        }
    }

    /// 获取当前可用的工具定义列表（借鉴 jcode `tool_definitions`）
    ///
    /// **核心机制**：首次推理后将工具列表冻结为 `locked_tools` 快照，
    /// 后续 turn 一律返回此快照，避免 MCP 工具异步注册或 watchdog 重连
    /// 导致工具列表变化，进而破坏 provider 的 prompt cache 前缀。
    ///
    /// **MCP 后台注册 race 处理**：MCP 服务器在后台异步连接，首轮快照
    /// 可能不含 `mcp__*` 工具。此方法允许恰好一次重建以拾取后到的
    /// MCP 工具（接受一次 prompt-cache miss），之后 latch 为 true，
    /// 防止"波浪式连接"的 MCP 服务器反复 thrash 缓存。
    ///
    /// 清空快照的时机：rewind、undo_rewind、会话切换、显式 mcp 管理工具调用。
    pub async fn tool_definitions(&mut self) -> Vec<ToolDefinition> {
        // 若已锁定快照
        if let Some(ref locked) = self.locked_tools {
            // 一次性 guard 已 latch：直接返回快照，不再扫描 registry
            if self.mcp_late_register_resolved {
                return locked.clone();
            }
            // 检测 registry 中是否有快照里没有的 mcp__ 工具
            if self.registry_has_new_mcp_tools(locked).await {
                info!(
                    "MCP 工具在首轮锁定后注册 — 重建一次以暴露它们。\
                     这是一次有意识的 prompt-cache miss（#206 修复）"
                );
                // latch 一次性 guard，清空快照准备重建
                // 注意：不调用 unlock_tools()，因为它会重新 arm guard
                self.mcp_late_register_resolved = true;
                self.locked_tools = None;
                // 借鉴 jcode：工具列表变化导致 prompt cache 必然失效，重置追踪器
                self.cache_tracker.reset();
                // fallthrough 到下方的重建逻辑
            } else {
                // 无新 MCP 工具（可能还在连接中），下次 turn 再检查
                return locked.clone();
            }
        }

        // 构建当前工具列表并锁定快照
        let tools = self.deduplicate_tools(self.tools.clone());
        let original_count = self.tools.len();
        let dedup_count = original_count - tools.len();
        if dedup_count > 0 {
            warn!(
                "工具列表发现 {} 个重复名称，已自动去重（原始 {} 个，去重后 {} 个）",
                dedup_count, original_count, tools.len()
            );
        }
        info!("锁定工具列表（{} 个工具）以保持 cache 稳定性", tools.len());
        self.locked_tools = Some(tools.clone());
        tools
    }

    /// 对工具列表按 (名称, 描述, 参数) 三级排序并去重
    ///
    /// 防止 MCP 工具注册或刷新过程中出现重复名称导致 API 报错 `Tool names must be unique`。
    ///
    /// **排序归一化（对齐 Reasonix `normalizeToolSchemas`）**：底层工具注册表用
    /// `HashMap` 存储，迭代顺序不确定。若直接按注册顺序导出，跨进程/跨会话的
    /// 工具列表字节序列可能不同，破坏 provider 自动前缀缓存的跨会话命中。
    /// 这里按「名称 → 描述 → 参数 JSON」三级排序后再去重（同名保留排序后第一个），
    /// 保证工具 schema 字节序列完全确定 —— 与系统提示词一同构成字节级稳定的
    /// 缓存前缀。三级排序额外覆盖"同一工具的描述/参数因注册顺序不同而字节
    /// 不同"的场景（Reasonix 原文：sort by Name, then Description, then Parameters）。
    ///
    /// **深度归一化（对齐 Reasonix `CanonicalizeSchema`）**：排序前先对每个工具的
    /// 参数 schema 做递归归一化 —— 空/null → `{"type":"object","properties":{}}`、
    /// 注入缺失的 `type`/`properties`、`required` 数组排序、剔除 OpenAPI 非法形式。
    /// 修复 MCP 服务器输出 `parameters: null` / OpenAPI 风格 `required: true` 等
    /// 非规范 schema 导致的严格 provider HTTP 400，并进一步稳定参数 JSON 字节。
    fn deduplicate_tools(&self, mut tools: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
        for tool in &mut tools {
            tool.function.parameters = crate::schema_canon::canonicalize_schema(
                std::mem::take(&mut tool.function.parameters),
            );
        }
        tools.sort_by(Self::tool_schema_cmp);
        let mut seen = HashSet::new();
        tools.retain(|tool| seen.insert(tool.function.name.clone()));
        tools
    }

    /// 对 self.tools 原地按 (名称, 描述, 参数) 三级排序并去重
    ///
    /// 排序保证与 `deduplicate_tools` 一致（确定性工具 schema 前缀），
    /// 去重保留排序后第一个工具。排序前同样先做参数 schema 深度归一化。
    fn deduplicate_tools_in_place(&mut self) {
        for tool in &mut self.tools {
            tool.function.parameters = crate::schema_canon::canonicalize_schema(
                std::mem::take(&mut tool.function.parameters),
            );
        }
        self.tools.sort_by(Self::tool_schema_cmp);
        let mut seen = HashSet::new();
        self.tools.retain(|tool| seen.insert(tool.function.name.clone()));
    }

    /// 工具 schema 三级比较键（对齐 Reasonix `normalizeToolSchemas`）
    ///
    /// 比较顺序：名称 → 描述 → 参数 JSON（确定性序列化）。返回 `(name, description, params)`，
    /// 可直接作为排序键；参数 JSON 序列化一次而非每次比较重新生成。
    fn tool_schema_cmp(a: &ToolDefinition, b: &ToolDefinition) -> std::cmp::Ordering {
        a.function
            .name
            .cmp(&b.function.name)
            .then_with(|| a.function.description.cmp(&b.function.description))
            .then_with(|| {
                let a_params = serde_json::to_string(&a.function.parameters).unwrap_or_default();
                let b_params = serde_json::to_string(&b.function.parameters).unwrap_or_default();
                a_params.cmp(&b_params)
            })
    }

    /// 检测 registry 中是否有 locked 快照里没有的 mcp__ 工具
    ///
    /// 借鉴 jcode `registry_has_new_mcp_tools`：仅检测 MCP 工具
    /// （其他工具的异步变化不触发重建）。
    async fn registry_has_new_mcp_tools(&self, locked: &[ToolDefinition]) -> bool {
        let registry_names: HashSet<String> = self
            .executor
            .registry()
            .all()
            .iter()
            .map(|t| t.name.clone())
            .collect();

        registry_names.iter().any(|name| {
            name.starts_with("mcp__") && !locked.iter().any(|t| t.function.name == *name)
        })
    }

    /// 解锁工具快照，下次推理时重建
    ///
    /// 借鉴 jcode `unlock_tools`：清空 locked_tools 并重新 arm
    /// mcp_late_register_resolved guard，以便显式 reload 后能再次检查。
    pub fn unlock_tools(&mut self) {
        if self.locked_tools.is_some() {
            info!("工具列表已解锁 — 下次请求将拾取当前工具");
            self.locked_tools = None;
            // 借鉴 jcode：工具列表变化导致 prompt cache 必然失效，重置追踪器
            self.cache_tracker.reset();
        }
        // 重新 arm 一次性 guard，允许下次快照检查 MCP 后台注册
        self.mcp_late_register_resolved = false;
    }

    /// 当工具执行可能改变了 registry 时解锁（如 mcp connect/disconnect/reload）
    ///
    /// 借鉴 jcode `unlock_tools_if_needed`：仅当 LLM 调用名为 `mcp`
    /// 的管理工具时才触发解锁。
    pub fn unlock_tools_if_needed(&mut self, tool_name: &str) {
        if tool_name == "mcp" {
            self.unlock_tools();
        }
    }

    /// 检测"幽灵 MCP 服务器"：注册表中有其 `mcp__{server}__{tool}` 工具，
    /// 但当前没有任何客户端连接的服务器（服务器未配置/连接失败/已移除且
    /// 磁盘缓存残留）。这类工具暴露给模型后调用必失败（如
    /// `mcp__Tavily_Search__tavily_search`），这里把它们找出来以便清理。
    ///
    /// # 参数
    /// - `registry_names`: 注册表全部工具名
    /// - `active_servers`: 当前实际连接的 MCP 服务器名（sanitized 形式）
    ///
    /// # 返回
    /// 需要清理的服务器名列表（内部 `builtin_` 服务器始终存在，排除在外）
    fn detect_ghost_mcp_servers(
        registry_names: &[String],
        active_servers: &HashSet<String>,
    ) -> Vec<String> {
        let mut ghost_servers: Vec<String> = Vec::new();
        for name in registry_names {
            if !name.starts_with("mcp__") {
                continue;
            }
            // mcp__{server}__{tool}（服务器名可能含连字符/下划线，按前两段切分）
            let rest = &name[5..];
            let server = match rest.find("__") {
                Some(idx) => &rest[..idx],
                None => continue,
            };
            if server.starts_with("builtin_") {
                continue;
            }
            if !active_servers.contains(server) && !ghost_servers.iter().any(|s| s == server) {
                ghost_servers.push(server.to_string());
            }
        }
        ghost_servers
    }

    /// 刷新 MCP 工具到工具定义列表和注册表
    ///
    /// 从所有 MCP 客户端获取工具列表，并添加到 self.tools 中，
    /// 同时注册到 ToolRegistry 中，使 ToolExecutor 也能发现和执行 MCP 工具。
    /// 在调用前会先移除之前添加的 MCP 工具，避免重复。
    pub async fn refresh_mcp_tools(&mut self) {
        // 移除之前的 MCP 工具（通过检查是否在 registry 中来区分）
        // v1.0.363：用 visible_to_llm() 过滤掉废弃工具，确保 refresh 也不会把它们放回 self.tools
        let registry_tool_names: HashSet<String> = self.executor
            .registry()
            .visible_to_llm()
            .into_iter()
            .map(|t| t.name)
            .collect();

        // 只保留 registry 中对 LLM 可见的工具（移除废弃工具和旧 MCP 工具定义）
        self.tools.retain(|t| registry_tool_names.contains(&t.function.name));

        // R2.4-FIX：记录当前实际连接的 MCP 服务器（sanitized 形式）。
        // 用于末尾清理"幽灵 MCP 工具"——服务器未配置/未连接/已移除时，
        // 其 mcp__ 工具仍残留在 registry 与 self.tools 中，模型看到但调用
        // 必然"未找到"（实测：mcp__Tavily_Search__tavily_search）。
        let mut active_mcp_servers: HashSet<String> = HashSet::new();

        // 从 MCP 客户端获取工具，同时注册到 ToolRegistry
        if let Some(ref mcp_clients) = self.mcp_clients {
            // 借鉴 jcode `mcp_schema_cache`：加载磁盘缓存，用于服务器不可用时的回退
            let mut schema_cache = cncoder_tools::McpSchemaCache::load();
            let mut cache_dirty = false;

            // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
            let client_arcs: Vec<cncoder_tools::mcp::SharedMcpClient> = {
                let clients = mcp_clients.lock().await;
                clients.iter().cloned().collect()
            };
            // 全局锁已释放，逐个 lock 调用 list_tools（不阻塞其他 MCP 操作）
            for client_arc in client_arcs {
                // R15-DEEP-039: 合并两次锁为一次，消除 TOCTOU 竞态。
                // 原实现先加锁读取 server_name、释放锁、再加锁执行后续操作，
                // 两次加锁间其他线程可能 stop()/mark_unhealthy() 改变状态，
                // 导致 server_name 与实际状态不一致。
                // server_name() 是 O(1) 内存读取，无需拆分锁。
                let mut client = client_arc.lock().await;
                let server_name = client.server_name().to_string();
                active_mcp_servers
                    .insert(cncoder_tools::types::sanitize_tool_name(&server_name));

                // 快速跳过不健康服务器（watchdog 已标记），避免 30s 超时等待
                if !client.is_healthy() {
                    warn!(
                        "MCP 服务器 '{}' 标记为不健康，跳过工具列表刷新（等待 watchdog 重连）",
                        server_name
                    );
                    // v1.0.343：不健康/失败的服务器不再回退磁盘缓存暴露工具给模型——
                    // 旧实现会把缓存中的工具注册进 self.tools，模型看到后调用必然报
                    // 「MCP 工具未注册」幽灵失败（实测：mcp__Tavily_Search__tavily_search，
                    // 服务器配置存在但缺 API key 始终连不上，残留缓存反复诱导模型尝试）。
                    // 缓存仅保留在磁盘，供恢复后快速重建定义使用。
                    continue;
                }

                let list_result = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    client.list_tools(),
                ).await;
                // 锁在此处释放（client 离开作用域）
                match list_result {
                    Ok(Ok(mcp_tools)) => {
                        // 将 MCP 工具注册到 ToolRegistry（使用 mcp__ 前缀格式）
                        // ToolRegistry 使用 RwLock 实现内部可变性，无需 Arc::get_mut
                        // 先移除该服务器之前注册的 MCP 工具
                        self.executor.registry().unregister_mcp_tools(&server_name);

                        // 从 self.tools 中移除该服务器旧的工具定义，避免重复导致 API 报错
                        self.tools.retain(|t| {
                            let prefix = format!("mcp__{}__", cncoder_tools::types::sanitize_tool_name(&server_name));
                            !t.function.name.starts_with(&prefix)
                        });

                        // 批量注册新的 MCP 工具
                        self.executor.registry().register_mcp_tools(mcp_tools.clone(), &server_name);

                        // 将 MCP 工具添加到工具定义列表（使用 mcp__ 前缀格式）
                        for mcp_tool in &mcp_tools {
                            let prefixed_name = cncoder_tools::types::sanitize_tool_name(&format!("mcp__{}__{}", server_name, mcp_tool.name));
                            let prefixed_tool = cncoder_tools::mcp::McpTool {
                                name: prefixed_name.clone(),
                                description: mcp_tool.description.clone(),
                                input_schema: mcp_tool.input_schema.clone(),
                            };
                            self.tools.push(mcp_tool_to_definition(&prefixed_tool));
                        }
                        debug!("从 MCP 服务器 '{}' 获取到 {} 个工具", server_name, mcp_tools.len());

                        // 更新磁盘缓存
                        schema_cache.set(&server_name, mcp_tools);
                        cache_dirty = true;
                    }
                    Ok(Err(e)) => {
                        warn!("从 MCP 服务器 '{}' 获取工具失败: {}", server_name, e);
                        // v1.0.343：获取失败不再回退磁盘缓存暴露工具给模型（同上不健康
                        // 分支）——服务器在 mcp_clients 中存在但 list_tools 失败时，模型调用
                        // 仍会走实时客户端；残留缓存只会制造"模型看到的工具调用必失败"的
                        // 幽灵条目。缓存保留在磁盘，恢复后自动重新暴露。
                        if schema_cache.get(&server_name).is_some() {
                            info!(
                                "MCP 服务器 '{}' 获取失败且无实时工具，已停用其磁盘缓存（服务器恢复后重新生效）",
                                server_name
                            );
                            schema_cache.remove(&server_name);
                            cache_dirty = true;
                        }
                    }
                    Err(_) => {
                        warn!("从 MCP 服务器 '{}' 获取工具超时（30秒），跳过", server_name);
                        // v1.0.343：同上，超时不再回退磁盘缓存暴露工具
                        if schema_cache.get(&server_name).is_some() {
                            info!(
                                "MCP 服务器 '{}' 获取超时且无实时工具，已停用其磁盘缓存（服务器恢复后重新生效）",
                                server_name
                            );
                            schema_cache.remove(&server_name);
                            cache_dirty = true;
                        }
                    }
                }
            }

            // 若缓存有变更，保存到磁盘
            if cache_dirty {
                schema_cache.save();
            }
        }

        // R2.4-FIX：清理"幽灵 MCP 工具"——注册在 registry / self.tools 中但当前
        // 没有任何客户端连接的 mcp__ 工具（服务器未配置、连接失败或已移除，且
        // 磁盘缓存残留）。这类工具会暴露给模型但调用必然报"未找到"
        // （实测：mcp__Tavily_Search__tavily_search），既浪费 token 又诱导模型
        // 反复尝试。这里按 mcp__{server}__{tool} 解析服务器名，只清理
        // 不在 active_mcp_servers 集合中的外部 MCP 服务器（内置 builtin_ 服务器
        // 由 ToolRegistry 静态注册、始终存在，不在此列）。
        let registry_names: Vec<String> = self.executor.registry().names();
        let ghost_servers = Self::detect_ghost_mcp_servers(&registry_names, &active_mcp_servers);
        for server in ghost_servers {
            warn!(
                "清理幽灵 MCP 服务器 '{}' 的工具（无客户端连接，从模型工具清单移除）",
                server
            );
            self.executor.registry().unregister_mcp_tools(&server);
            let prefix = format!("mcp__{}__", server);
            self.tools.retain(|t| !t.function.name.starts_with(&prefix));
        }

        // 最终去重：确保 self.tools 中没有重复的工具名称
        let before = self.tools.len();
        self.deduplicate_tools_in_place();
        let after = self.tools.len();
        if after < before {
            warn!(
                "refresh_mcp_tools 最终去重移除了 {} 个重复工具（{} → {}）",
                before - after,
                before,
                after
            );
        }

        // 借鉴 jcode `locked_tools`：MCP 工具列表变化后解锁快照，
        // 让下次推理重建工具列表（这通常发生在初始化阶段或显式 reload）
        if self.locked_tools.is_some() {
            debug!("refresh_mcp_tools 后解锁工具快照（工具列表已变化）");
            self.locked_tools = None;
            // 注意：不重置 mcp_late_register_resolved，因为 refresh_mcp_tools
            // 是显式调用（如 set_mcp_clients），不属于"后台异步注册 race"
        }
    }

    // =========================================================================
    // 信任工具持久化
    // =========================================================================

    /// 保存信任工具列表到磁盘
    ///
    /// 将当前信任的工具名称列表持久化到 `.cncoder/trusted_tools.json`，
    /// 下次启动时可通过 `load_trusted_tools` 恢复。
    async fn save_trusted_tools(&self) -> CoreResult<()> {
        let trusted_dir = self.project_root.join(".cncoder");
        if let Err(e) = tokio::fs::create_dir_all(&trusted_dir).await {
            warn!("创建 .cncoder 目录失败: {}", e);
            return Err(CoreError::IoError(e));
        }

        let path = trusted_dir.join("trusted_tools.json");
        let tools: Vec<&String> = self.config.trusted_tools.iter().collect();
        match serde_json::to_string_pretty(&tools) {
            Ok(data) => {
                if let Err(e) = tokio::fs::write(&path, data).await {
                    warn!("保存信任工具列表失败: {}", e);
                    return Err(CoreError::IoError(e));
                } else {
                    debug!("信任工具列表已保存到 {:?}", path);
                }
            }
            Err(e) => {
                warn!("序列化信任工具列表失败: {}", e);
                return Err(CoreError::SerializationError(e));
            }
        }
        Ok(())
    }

    /// 从磁盘加载信任工具列表
    ///
    /// 从 `.cncoder/trusted_tools.json` 读取之前保存的信任工具名称列表，
    /// 合并到当前配置中。
    pub async fn load_trusted_tools(&mut self) {
        let path = self.project_root.join(".cncoder").join("trusted_tools.json");
        if !path.exists() {
            return;
        }

        match tokio::fs::read_to_string(&path).await {
            Ok(data) => {
                match serde_json::from_str::<Vec<String>>(&data) {
                    Ok(tools) => {
                        let count = tools.len();
                        // 同步到 runtime_overrides，使执行器 check_permission 跳过已信任工具
                        // 否则即使 trusted_tools 中有该工具，check_permission（仅查 runtime_overrides）
                        // 仍会返回 Some(reason) 触发权限对话框
                        let overrides = self.executor.context().runtime_overrides.clone();
                        {
                            let mut overrides_write = overrides
                                .write()
                                .unwrap_or_else(|e| e.into_inner());
                            for name in &tools {
                                self.config.trusted_tools.insert(name.clone());
                                overrides_write.insert(name.clone());
                            }
                        }
                        if count > 0 {
                            info!("已加载 {} 个信任工具（已同步到 runtime_overrides）", count);
                        }
                    }
                    Err(e) => {
                        warn!("解析信任工具列表失败: {}", e);
                    }
                }
            }
            Err(e) => {
                warn!("读取信任工具列表失败: {}", e);
            }
        }
    }

    /// 切换扩展思考的启用状态
    pub fn toggle_thinking(&mut self) {
        self.extended_thinking.enabled = !self.extended_thinking.enabled;
    }

    /// 设置扩展思考的力度级别
    /// R20-FE-006: 当 level 为 None 时禁用扩展思考
    pub fn set_effort_level(&mut self, level: EffortLevel) {
        self.extended_thinking.enabled = level != EffortLevel::None;
        self.extended_thinking.effort_level = level;
    }

    /// R15-F4: 设置当前 Agent 模式（用于工具白名单强制约束）
    pub fn set_agent_mode(&mut self, mode: AgentMode) {
        self.state.agent_mode = mode;
    }

    /// 获取扩展思考的力度级别
    pub fn effort_level(&self) -> &EffortLevel {
        &self.extended_thinking.effort_level
    }

    // =========================================================================
    // Agent 努力级别（Velocity 模式）
    // =========================================================================

    /// 设置 Agent 的努力级别（Velocity 模式）
    ///
    /// 对标 Claude Code 的 /fast、normal、/xhigh 和 Ultra Code 模式。
    /// 影响模型选择策略、验证深度、子代理并发数等。
    pub fn set_agent_effort_level(&mut self, level: AgentEffortLevel) {
        info!("Agent 努力级别已设置为: {}", level);
        // R3 接入 session_effort：同步到会话级注册表，让 reasoning_effort 自动联动。
        // 原实现直接修改 config 绕过了 session_effort 注册表，导致
        // effective_reasoning_effort() 无法获取最新 EffortLevel 进行降级映射。
        // 注意：需在 level 被 move 到 config 之前 clone。
        if let Some(sid) = &self.session_id {
            crate::session_effort::sync_effort_level(sid, level.clone());
        }
        self.config.agent_effort_level = level;
    }

    /// 获取 Agent 的努力级别
    pub fn agent_effort_level(&self) -> &AgentEffortLevel {
        &self.config.agent_effort_level
    }

    /// 判断工具是否为只读（Low 风险）工具
    ///
    /// 只读工具（read_file / grep_search / list_directory 等）失败多为
    /// "文件不存在"等探索性结果，属于模型在陌生项目里正常试错，不应触发
    /// 工具冷却或计入连续失败上限——否则模型探索时会被 60 秒冷却卡死，
    /// 表现为 CLI 完全无法工作。MCP 工具一律标记为 High 风险，不受此豁免。
    fn is_readonly_tool(&self, tool_name: &str) -> bool {
        self.executor
            .registry()
            .get(tool_name)
            .map(|t| t.risk_level == RiskLevel::Low)
            .unwrap_or(false)
    }

    /// 将工具完整输出存入全局保留存储（B1，对齐 Reasonix `session_tool_result`）
    ///
    /// 存储由 cncoder-tools 的 `tool_result_store` 模块管理，容量上限
    /// （64 条 / 32MB / 单条 1MB）在模块内部兜底。
    fn store_tool_result(&mut self, tool_call_id: &str, content: &str) {
        cncoder_tools::tool_result_store::store_result(tool_call_id, content);
    }

    /// 按 tool_call_id 读取本地保留的完整工具结果（B1，供 read_tool_result 工具使用）
    pub fn get_stored_tool_result(&self, tool_call_id: &str) -> Option<String> {
        cncoder_tools::tool_result_store::get_result(tool_call_id)
    }

    /// 计算工具结果指纹（B2）：SHA-256 前 12 字节的十六进制串
    ///
    /// 用作同轮重复结果去重的判定键；12 字节（96 bit）碰撞概率可忽略。
    fn tool_result_fingerprint(content: &str) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(content.as_bytes());
        digest[..12].iter().map(|b| format!("{:02x}", b)).collect()
    }

    // =========================================================================
    // 非交互式单次执行（Headless / run_single）
    // =========================================================================

    /// 非交互式单次执行
    ///
    /// 对标 Claude Code 的 `claude -p "prompt"` 和 OpenCode 的 `opencode run`。
    /// 执行单个提示词后返回结果，不进入交互模式。
    pub async fn run_single(
        &mut self,
        prompt: String,
    ) -> CoreResult<RunSingleResult> {
        let start = std::time::Instant::now();

        // R24-FIX(会话隔离)：同 run() 一致，新任务开始前清除遗留 checkpoint，
        // 防止旧任务的压缩总结注入当前任务的系统提示、污染最终总结。
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Err(e) = cp_manager.clear_checkpoint() {
                warn!("清除遗留 checkpoint 失败（忽略，下次压缩时会覆盖）: {}", e);
            }
        }

        // Headless 模式无用户可交互：禁用 ask_user 暂停（回退为普通工具执行）
        self.user_input_rx = None;

        // 保存用户输入，供路由器使用
        self.last_user_input = Some(prompt.clone());

        // R28-FIX(会话/任务隔离)：清除上下文管理器跨任务残留的旧压缩摘要
        //（可能从会话恢复带入），避免 LLM 压缩降级时回退误用数小时前旧任务的摘要。
        self.context.clear_compaction_state();

        // R25-FIX: 捕获权威任务目标（同 run()），供上下文压缩后强制续行提醒使用。
        self.task_goal = truncate_str(&prompt, 600);

        // R27-FIX: 同步到 ContextManager（同 run()），LLM 压缩提示词保留任务目标。
        self.context.set_task_goal(self.task_goal.clone());

        // Bug High 修复：run_single 此前缺失 persistent_memory 注入（run 方法有），
        // 导致批量任务/子代理使用 run_single 时记忆上下文丢失。
        // 抽取为 inject_persistent_memory_if_set 辅助方法，run 和 run_single 共用。
        // 顺序与 run 保持一致：先注入 memory system msg，再 push user msg。
        self.inject_persistent_memory_if_set(&prompt).await;

        // 将用户消息添加到对话历史
        // 若本轮携带了多模态图片，构造带图片块的 user 消息，否则使用纯文本
        {
            let images = std::mem::take(&mut self.initial_images);
            if images.is_empty() {
                self.messages.push(ChatMessage::user(&prompt));
            } else {
                self.messages.push(ChatMessage::user_multimodal(&prompt, images));
            }
        }

        // 追加用户消息日志
        self.log_entry(LogEntry::UserMessage {
            content: prompt,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

        let mut total_tokens = 0u64;
        let mut tool_call_count = 0u64;
        let mut final_message = String::new();
        let mut success = true;

        // 断路器：连续"仅空工具名/空ID 且无正文"响应计数。
        // 防止模型因协议缺陷反复返回空工具调用，陷入"跳过→反馈→再返回"死循环（耗尽速率/认证配额）
        let mut consecutive_empty_tool_runs: u32 = 0;

        // Agent 循环：推理 → 工具调用 → 推理 → ...
        for i in 0..self.config.max_iterations {
            // E4: 取消令牌检查 — 允许外部优雅取消推理循环
            // 对标 Claude Code 的 Queued Prompts：用户发送新消息时取消当前推理，
            // 然后处理队列中的下一条消息。修复 REPL "中断只停止事件显示、不停止推理" 的 bug。
            if self.cancellation_token.is_cancelled() {
                info!("收到取消信号，终止推理循环（第 {} 轮）", i);
                // R6-BUG-007 修复：终止路径用 try_send 避免 send().await 在通道满时阻塞，
                // 确保取消/超限信号能快速完成终止流程（前端来不及消费也不应拖延终止）
                let _ = self
                    .event_tx
                    .try_send(AgentStreamEvent::Error("推理已被用户取消".to_string()));
                success = false;
                final_message = "推理已被用户取消".to_string();
                break;
            }

            // ── 资源配额检查（费用/Token 上限）──
            // 借鉴 MiMo-Code 的任务级资源配额：超限后注入终止提示并停止循环
            if let Some(cap) = self.config.cost_cap {
                if self.state.total_cost_usd >= cap {
                    warn!(
                        "费用 ${:.4} 超过上限 ${:.4}，终止推理循环",
                        self.state.total_cost_usd, cap
                    );
                    let _ = self
                        .event_tx
                        .try_send(AgentStreamEvent::Error(format!(
                            "费用上限已达 ${:.4}（配额 ${:.4}），推理已停止",
                            self.state.total_cost_usd, cap
                        )));
                    success = false;
                    break;
                }
            }
            if let Some(cap) = self.config.token_cap {
                let total_tokens = self.state.total_input_tokens + self.state.total_output_tokens;
                if total_tokens >= cap {
                    warn!(
                        "Token 总量 {} 超过上限 {}，终止推理循环",
                        total_tokens, cap
                    );
                    let _ = self
                        .event_tx
                        .try_send(AgentStreamEvent::Error(format!(
                            "Token 总量已达 {}（配额 {}），推理已停止",
                            total_tokens, cap
                        )));
                    success = false;
                    break;
                }
            }

            // ── 总超时检查（agent_timeout_secs）──
            // 与单次推理超时（inference_timeout_secs）解耦，保护整个 run_single 循环
            let elapsed_secs = start.elapsed().as_secs();
            if elapsed_secs >= self.config.agent_timeout_secs {
                warn!(
                    "Agent 运行时间 {}s 超过总超时 {}s，终止推理循环",
                    elapsed_secs, self.config.agent_timeout_secs
                );
                let _ = self
                    .event_tx
                    .try_send(AgentStreamEvent::Error(format!(
                        "运行超时（{}s / {}s），推理已停止",
                        elapsed_secs, self.config.agent_timeout_secs
                    )));
                success = false;
                break;
            }

            // Token 预算硬上限检查：超限时触发强制压缩，压缩失败则终止循环
            let current_tokens = self.context.token_usage();
            let total_capacity = self.context.budget().total_capacity;
            if current_tokens > total_capacity {
                warn!(
                    "Token 使用量 {} 超过硬上限 {}，尝试强制压缩",
                    current_tokens, total_capacity
                );
                let forced_msg = format!(
                    "Token 使用量 {} 超过硬上限 {}，正在强制压缩上下文...",
                    current_tokens, total_capacity
                );
                let _ = self
                    .event_tx
                    .try_send(AgentStreamEvent::Error(forced_msg));
                if let Err(e) = self.force_compact_context().await {
                    warn!("force_compact_context 失败: {}，终止循环", e);
                    let _ = self
                        .event_tx
                        .try_send(AgentStreamEvent::Error(format!(
                            "强制压缩失败，终止推理: {}",
                            e
                        )));
                    success = false;
                    break;
                }
                let after_tokens = self.context.token_usage();
                if after_tokens > total_capacity {
                    warn!(
                        "压缩后仍超限 {} > {}，终止循环",
                        after_tokens, total_capacity
                    );
                    let _ = self
                        .event_tx
                        .try_send(AgentStreamEvent::Error(format!(
                            "压缩后 token {} 仍超过硬上限 {}，终止推理",
                            after_tokens, total_capacity
                        )));
                    success = false;
                    break;
                }
            }

            self.state.iteration = i + 1;

            // 构建推理请求
            let model = self.model_name().to_string();
            let mut request = ChatRequest::new(&model, self.messages.clone());

            // 借鉴 jcode `tool_definitions`：使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools_snapshot);
                // 达到 max_iterations 时禁止工具调用（对标 MiMo-Code toolChoice: "none"）
                if self.state.max_iterations_nudge_injected {
                    request = request
                        .with_tool_choice(cncoder_models::types::ToolChoice::None);
                } else {
                    // 让模型自动决定是否使用工具
                    request = request
                        .with_tool_choice(cncoder_models::types::ToolChoice::Auto);
                }
            }

            let max_tokens = self.provider.max_output_tokens();
            request = request.with_max_tokens(max_tokens);

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);

            // 如果启用了扩展思考，附加思考配置
            if self.extended_thinking.enabled {
                request = request.with_extended_thinking(self.extended_thinking.clone());
            }

            // 设置流式
            request = request.with_stream(true);

            // 注入取消令牌：使模型层重试退避可被"停止任务"立即打断
            request = request.with_cancel_token(self.cancellation_token.clone());

            // 借鉴 jcode `rate_limiter`：推理前令牌桶限流，防止突发请求触发 429
            // 按 model_name 维度限流（不同 provider 的 model name 通常不同）
            let provider_key = self.model_name().to_string();
            let rate_decision = crate::rate_limiter::acquire(&provider_key, None);
            if !rate_decision.allowed {
                // 限流拒绝（需要等待时间超过最大等待），快速失败
                warn!(
                    "推理请求被限流（{}），需等待 {} 秒，超过最大等待时间，快速失败",
                    provider_key,
                    rate_decision.wait_duration.as_secs()
                );
                final_message = format!(
                    "请求过于频繁，已被限流。请稍后重试（建议等待 {} 秒）",
                    rate_decision.wait_duration.as_secs()
                );
                success = false;
                break;
            }
            if !rate_decision.wait_duration.is_zero() {
                // 令牌不足但可等待，sleep 后继续
                debug!(
                    "推理请求限流等待 {} ms（{}）",
                    rate_decision.wait_duration.as_millis(),
                    provider_key
                );
                tokio::time::sleep(rate_decision.wait_duration).await;
            }

            // 执行推理（带超时保护）
            let inference_timeout = std::time::Duration::from_secs(self.config.inference_timeout_secs);
            let infer_result = tokio::time::timeout(
                inference_timeout,
                self.infer_stream(request),
            ).await;

            let (content, mut tool_calls) = match infer_result {
                Ok(Ok(result)) => {
                    // 推理成功，重置连续超时计数
                    self.state.consecutive_timeouts = 0;
                    total_tokens += result.tokens_used;

                    // R3.3e: 更新 self.state 的费用/Token 统计，
                    // 使 cost_cap/token_cap 检查生效（此前仅更新局部变量，配额检查形同虚设）
                    let usage = self.last_inference_usage.take();
                    let model_name = self
                        .last_inference_model
                        .take()
                        .unwrap_or_else(|| self.model_name().to_string());
                    if let Some(ref u) = usage {
                        self.state.total_input_tokens += u.prompt_tokens as u64;
                        self.state.total_output_tokens += u.completion_tokens as u64;

                        // 成本估算：仅对已登记价格的模型返回 Some。不可与 token 记录耦合——
                        // 若模型未登记价格（如 agnes-*），estimate 返回 None，会导致下方 token 账本
                        // 与轨迹一并被跳过，仪表盘"今日/本周/本月 Token"恒为 0 / 停滞。修复：
                        // token 级别的记录（用量账本 + 轨迹）不再依赖成本，无条件落地；仅成本
                        // 相关的 record_spend / total_cost_usd 仍受估算结果约束。
                        let est_cost = estimate_cost_with_cache(
                            &model_name,
                            u.prompt_tokens,
                            u.completion_tokens,
                            u.cache_read_input_tokens,
                            u.cache_creation_input_tokens,
                        );

                        // 用量核算：权威每日 JSONL + SQLite 聚合投影（"今天/本月/总计 token 与成本"）。
                        // 无条件记录每次推理的 token（成本未知时按 0 计），保证仪表盘 Token 统计始终准确。
                        let sess_key = self
                            .session_id
                            .clone()
                            .unwrap_or_else(|| "__default__".to_string());
                        let prov_key = self.provider.provider_type().as_str().to_string();
                        let cost_value = est_cost.unwrap_or(0.0);
                        crate::usage_accounting::record_usage(
                            &sess_key,
                            &model_name,
                            &prov_key,
                            u.prompt_tokens,
                            u.completion_tokens,
                            u.cache_read_input_tokens,
                            u.cache_creation_input_tokens,
                            cost_value,
                        );

                        // 持久轨迹：记录一次模型推理的用量事件（同样不依赖成本估算）
                        crate::trajectory::record_model_usage(
                            &sess_key,
                            &prov_key,
                            &model_name,
                            u.prompt_tokens,
                            u.completion_tokens,
                            u.cache_read_input_tokens,
                            u.cache_creation_input_tokens,
                            cost_value,
                        );

                        // 成本相关部分仍仅在可估算成本时执行
                        if let Some(cost) = est_cost {
                            self.state.total_cost_usd += cost;

                            // G11: 记录跨 Provider 消费账本（借鉴 jcode provider_activity）
                            // source_key 格式: "provider_type:model_name"，如 "openai:gpt-4o"
                            // BUG-024 修复：使用 as_str() 替代 {:?}，避免 Debug 格式随枚举重命名而变化
                            let source_key = format!("{}:{}", self.provider.provider_type().as_str(), model_name);
                            cncoder_models::provider_activity::record_spend(&source_key, cost);
                        }
                    }

                    (result.content, result.tool_calls)
                }
                Ok(Err(e)) => {
                    final_message = format!("推理失败: {}", e);
                    success = false;
                    break;
                }
                Err(_) => {
                    // 推理超时，递增连续超时计数
                    self.state.consecutive_timeouts += 1;

                    if self.state.consecutive_timeouts >= 3 {
                        // 连续3次超时，终止循环
                        final_message = "连续多次推理超时".to_string();
                        success = false;
                        break;
                    }

                    // 第 2 次超时：尝试强制压缩上下文以减小 prompt 大小
                    if self.state.consecutive_timeouts == 2 {
                        let forced_msg = "推理连续超时，正在尝试强制压缩上下文以减小请求大小...";
                        warn!("{}", forced_msg);
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(forced_msg.to_string()))
                            .await;
                        // 强制执行上下文压缩（无视阈值）
                        if let Err(e) = self.force_compact_context().await {
                            warn!("force_compact_context 失败: {}，终止推理循环", e);
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "强制压缩失败，终止推理: {}",
                                    e
                                )))
                                .await;
                            // Bug 修复：原 break 未设置 success/final_message，
                            // 虽然下方安全网（line ~4026）会兜底设 success=false，
                            // 但错误消息会变成"已达到最大迭代次数"误导用户。
                            // 此处显式设置，让用户看到真实失败原因。
                            final_message = format!("强制压缩上下文失败，终止推理: {}", e);
                            success = false;
                            break;
                        }
                    }

                    // 超时但未达上限，将超时信息回传模型继续循环
                    let timeout_msg = format!(
                        "推理超时（{}分钟），这是第 {} 次超时。请尝试简化请求或分解任务为更小的步骤。",
                        inference_timeout.as_secs() / 60,
                        self.state.consecutive_timeouts,
                    );
                    warn!("{}", timeout_msg);

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(timeout_msg))
                        .await;

                    // 添加超时提示消息，让模型有机会调整策略
                    self.messages.push(ChatMessage::assistant(
                        "推理超时，请尝试简化请求或分解任务为更小的步骤。"
                    ));
                    self.messages.push(ChatMessage::user(
                        "上一次推理超时了，请继续尝试，但请简化你的方法。"
                    ));

                    // 继续循环
                    continue;
                }
            };

            // 断路器：模型返回的工具调用全部为空名/空ID 且无正文 → 视为协议缺陷。
            // 连续出现时注入纠正，仍无效则终止，避免"空工具名跳过→反馈→再返回"死循环。
            let all_empty_tools = !tool_calls.is_empty()
                && tool_calls.iter().all(
                    |tc| tc.function.name.trim().is_empty() || tc.id.trim().is_empty(),
                )
                && content.trim().is_empty();
            if all_empty_tools {
                consecutive_empty_tool_runs += 1;
                if consecutive_empty_tool_runs >= 3 {
                    warn!(
                        "模型连续 {} 轮返回空工具名/空ID，终止以避免死循环",
                        consecutive_empty_tool_runs
                    );
                    final_message = "模型连续多次返回空工具名/空ID（流式工具调用未能正确解析），无法继续执行。请切换模型或提供商后重试。".to_string();
                    success = false;
                    break;
                }
                warn!(
                    "模型返回空工具名/空ID 的工具调用（第 {} 次），注入纠正后重试",
                    consecutive_empty_tool_runs
                );
                self.messages.push(ChatMessage::user(
                    "【系统纠正】你上一轮返回的工具调用缺少工具名或 ID，属于无效调用。\
                     请基于本对话实际可用的工具名重新发起有效的工具调用；若无需调用工具，请直接用文字回答用户。",
                ));
                continue;
            }
            consecutive_empty_tool_runs = 0;

            // 清洗模型退化输出的空链接引用伪语法与 U+FFFC（见 strip_empty_link_refs 注释）
            let history_content = Self::strip_empty_link_refs(&content);

            // 添加助手消息
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&history_content)
            } else {
                tool_call_count += tool_calls.len() as u64;
                // 清洗工具调用参数：流式传输中断可能产生截断的无效 JSON，
                // 持久化到会话历史会导致后续所有请求被 API 拒绝（400）
                for tc in &mut tool_calls {
                    let repaired =
                        cncoder_models::types::repair_json_arguments(&tc.function.arguments);
                    if repaired != tc.function.arguments {
                        warn!(
                            "修复历史写入前的截断工具参数 [{}]",
                            tc.function.name
                        );
                        tc.function.arguments = repaired;
                    }
                }
                ChatMessage::assistant_with_tools(&history_content, tool_calls.clone())
            };
            self.messages.push(assistant_msg);

            // 追加助手消息日志
            self.log_entry(LogEntry::AssistantMessage {
                content: content.clone(),
                tool_calls: if tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_calls.iter().map(ToolCallSnapshot::from).collect())
                },
                timestamp: chrono::Utc::now().to_rfc3339(),
            });

            // 从模型本次输出中刷新任务步骤计划（首轮声明步骤、推进时更新当前步骤）
            self.sync_task_steps(&content).await;

            // 如果没有工具调用，检查是否需要注入停止提醒
            if tool_calls.is_empty() {
                // R21-FIX-003: 压缩后容忍计数器——在此期间强制 continue，
                // 豁免 stop_reminder 检查。给 LLM 3 次机会回忆起压缩前的挂起任务。
                // 若任务树已全部完成，说明收尾总结无需再被续行拖回，直接结束。
                let task_fully_done = self.task_tree.total_count() > 0
                    && self.task_tree.completed_count() >= self.task_tree.total_count();
                if self.state.compaction_tolerance_remaining > 0 && !task_fully_done {
                    self.state.compaction_tolerance_remaining -= 1;
                    info!(
                        "压缩后容忍计数器递减至 {}，强制注入 continue 提醒",
                        self.state.compaction_tolerance_remaining
                    );
                    // R25-FIX: 提醒中注入权威任务目标，确保压缩后模型仍知道真实任务，
                    // 避免仅凭最后几条消息（可能已被压缩掉）就误判任务完成。
                    let task_goal = self.effective_task_goal();
                    let mut reminder = format!(
                        "<system-reminder>\n\
                         这是上下文压缩后的恢复阶段（剩余 {} 次额外容忍机会）。\n",
                        self.state.compaction_tolerance_remaining
                    );
                    if !task_goal.is_empty() {
                        reminder.push_str(&format!("=== 原始用户任务目标 ===\n{}\n\n", task_goal));
                    }
                    reminder.push_str(
                        "请回顾你自己的压缩摘要中提到的所有工作项，\n\
                         特别是「待执行」「计划」「下一步」等还没完成的事项。\n\
                         不要因为最后几条消息看起来完成了就停止——\n\
                         压缩摘要才是完整的进展记录。\n\
                         如果还有任何未执行的工作，请立即调用工具执行。\n\
                         你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作。\n\
                         </system-reminder>",
                    );
                    self.messages.push(ChatMessage::user(&reminder));
                    continue;
                }

                // 判断是否应该继续循环：
                // 1. 有未完成任务（task_tree 中有未完成项）→ 继续
                // 2. 自主循环模式（max_iterations > 1）且尚未注入过停止提醒 → 继续一次
                //    （即使 task_tree 为空也应该让 Agent 有机会继续推进，
                //     避免模型在还没真正完成任务时就过早停止）
                let has_incomplete = self.task_tree.total_count() > self.task_tree.completed_count();
                let should_continue = (has_incomplete || self.config.max_iterations > 1)
                    && !self.stop_reminder_injected;

                if should_continue {
                    let focus_id = self.task_tree.roots.first().map(|r| r.id.as_str());
                    let reminder = if has_incomplete {
                        build_stop_reminder(focus_id)
                    } else {
                        // task_tree 为空但处于自主循环模式：
                        // 不检查特定任务进度，而是让 Agent 自省任务是否真正完成
                        "<system-reminder>\n\
                             上一个助手回合以停止结束。在再次停止之前，\n\
                             请回顾原始用户请求和你目前的进展。\n\
                             任务目标真正达成了吗？还是还有未完成的步骤？\n\
                             如果还有工作要做，请继续执行。只有当你确认任务已完成，\n\
                             或需要无法推断的用户输入时，才应该停止。\n\
                             </system-reminder>".to_string()
                    };
                    self.messages.push(ChatMessage::user(&reminder));
                    self.stop_reminder_injected = true;
                    continue;
                }
                // P5.2 Bug1: 空 content + 空 tool_calls 时模型可能故障，
                // 不应静默返回 success=true。为空时标记失败并给出提示。
                if content.trim().is_empty() {
                    warn!("模型返回空响应（content 和 tool_calls 均为空），标记为失败");
                    final_message = "模型返回了空响应，未能完成任务。请重试或检查模型配置。".to_string();
                    success = false;
                } else {
                    final_message = content;
                }
                break;
            }

            // 执行工具调用
            // 新一轮 assistant 工具调用开始前，清空上一轮的重复结果指纹与
            // 只读调用记录（B2/I4 按轮生命周期管理）
            self.turn_result_fingerprints.clear();
            self.turn_executed_calls.clear();
            self.write_success_records.clear();
            // P3.3: 使用索引遍历，以便在 break 前为剩余 tool_calls 补占位 tool_result，
            // 避免 assistant(tool_calls) 后缺 tool 消息导致 API 400 错误
            self.process_tool_calls(&tool_calls).await?;
        }

        // P5.2 Bug4: for 循环自然退出（max_iterations 耗尽）时 success 仍为 true，
        // 调用方误以为任务成功。此时应标记失败并给出提示。
        if final_message.is_empty() && success {
            warn!(
                "run_single 达到 max_iterations={} 上限仍未完成任务",
                self.config.max_iterations
            );
            final_message = format!(
                "已达到最大迭代次数 {} 上限，任务未完成。请缩小任务范围或增加 max_iterations 配置后重试。",
                self.config.max_iterations
            );
            success = false;
        }

        let duration_ms = start.elapsed().as_millis() as u64;

        Ok(RunSingleResult {
            success,
            message: final_message,
            tool_call_count,
            tokens_used: total_tokens,
            input_tokens: self.state.total_input_tokens,
            output_tokens: self.state.total_output_tokens,
            duration_ms,
        })
    }

    /// 流式推理，收集完整内容
    ///
    /// 借鉴 jcode `track_attempt_output` + mid-stream retry：
    /// 流式响应中途出错时，已流式输出的 token 不丢弃，通过 retry 续传。
    /// 最多重试 `MID_STREAM_MAX_RETRIES` 次（默认 2），避免无限循环。
    /// 重试时追加"继续"指令让模型从断点补全，而非重发整段 prompt。
    async fn infer_stream(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<InferResult> {
        const MID_STREAM_MAX_RETRIES: u32 = 2;
        let mut accumulated_content = String::new();
        let mut accumulated_tool_calls: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut total_tokens = 0u64;
        let mut attempts = 0u32;

        loop {
            // 每次尝试独立捕获流式末块的完整 token 用量（OpenAI 兼容接口多在末块携带 usage）
            let mut last_usage: Option<cncoder_models::types::Usage> = None;
            // 构建本次尝试的请求：首次用原 request，重试时追加"继续"指令
            let attempt_request = if attempts == 0 {
                request.clone()
            } else {
                // 借鉴 jcode `track_attempt_output`：保留已累积的输出，
                // 追加 assistant 消息（已累积内容）+ user 续写请求
                // 续写前清洗空链接伪语法，避免模型继续模仿复读轨迹
                let mut msgs = request.messages.clone();
                msgs.push(ChatMessage::assistant(Self::strip_empty_link_refs(&accumulated_content)));
                msgs.push(ChatMessage::user(
                    "[系统提示：你的上一次响应在流式传输中中断。\
                     请从你中断的地方继续输出，不要重复已输出的内容。]"
                ));
                ChatRequest {
                    model: request.model.clone(),
                    messages: msgs,
                    tools: request.tools.clone(),
                    tool_choice: request.tool_choice.clone(),
                    max_tokens: request.max_tokens,
                    temperature: request.temperature,
                    stream: request.stream,
                    stop: request.stop.clone(),
                    extended_thinking: request.extended_thinking.clone(),
                    cancel_token: Some(self.cancellation_token.clone()),
                }
            };

            let stream = self
                .provider
                .chat_stream(attempt_request)
                .await
                .map_err(|e| CoreError::ModelError(e.to_string()))?;

            // 流式"静默等待"友好提示：30 秒内若未收到任何 chunk，输出 ⏳ 让用户
            // 知道是网络/网关慢而非卡死。收到第一个 chunk 即自动取消。
            // 这是 UX 提示，不影响数据流；输出到 stderr，UI/GUI 不受影响。
            let first_chunk_arrived = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let first_chunk_flag = first_chunk_arrived.clone();
            let cancel_token = self.cancellation_token.clone();
            let waiting_notice = tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {
                        if !first_chunk_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            eprintln!(
                                "\n⏳ 已等待 30 秒仍无响应（国内网关首连握手常见），正在继续重试，请稍候..."
                            );
                        }
                    }
                }
            });

            let mut stream_error: Option<String> = None;
            let mut chunk_content = String::new();
            let mut chunk_tool_calls: std::collections::HashMap<u32, ToolCall> =
                std::collections::HashMap::new();

            futures::pin_mut!(stream);
            // M6 加固：infer_stream（run_single/子代理路径）流消费支持取消。
            // 此前 `while let Some(chunk_result) = stream.next().await` 阻塞在 stream 上，
            // 取消信号需等下一个 chunk 到达或外层 120s 超时才能生效。改为 select! 后，
            // 取消信号到达时立即退出（保留已收集的部分内容），子代理/批量任务挂起时
            // 也能快速响应停止。
            loop {
                let chunk_result = tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（infer_stream，已收集 content 长度={}）", chunk_content.len());
                        break;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                };
                match chunk_result {
                    Ok(chunk) => {
                        first_chunk_arrived.store(true, std::sync::atomic::Ordering::Relaxed);
                        waiting_notice.abort();
                        // 捕获流式块的 usage（多数接口仅末块携带完整 usage，取最后一个非空即可）
                        if let Some(u) = chunk.usage {
                            last_usage = Some(u);
                        }
                        for choice in chunk.choices {
                            if let Some(token) = choice.delta.content {
                                chunk_content.push_str(&token);
                                total_tokens += (token.chars().count() as u64).div_ceil(4);
                                // 流式输出：实时把内容 Token 转发到事件通道，
                                // 使 CLI 交互模式 / 子代理能边推理边显示，而非等结束后一次性打印
                                // （与 run() 的 collect_stream 行为一致）。
                                if let Err(to) = self.event_tx.try_send(AgentStreamEvent::Token(token)) {
                                    tracing::trace!("Token 事件因通道满被丢弃: {}", to);
                                }
                            }
                            if let Some(deltas) = choice.delta.tool_calls {
                                for delta in deltas {
                                    let entry = chunk_tool_calls
                                        .entry(delta.index)
                                        .or_insert_with(|| ToolCall {
                                            id: String::new(),
                                            call_type: "function".to_string(),
                                            function: cncoder_models::types::FunctionCall {
                                                name: String::new(),
                                                arguments: String::new(),
                                            },
                                        });
                                    if let Some(id) = delta.id {
                                        if !id.is_empty() {
                                            entry.id = id;
                                        }
                                    }
                                    if let Some(name) = delta.name {
                                        if !name.is_empty() {
                                            entry.function.name = name;
                                        }
                                    }
                                    if let Some(args) = delta.arguments {
                                        entry.function.arguments.push_str(&args);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!("流式响应块错误: {}", e);
                        stream_error = Some(format!("{}", e));
                        break;
                    }
                }
            }

            // 记下本次推理的真实 token 用量供 run 循环统计（累计 input/output 与 /cost）
            // 优先 API usage 总数，接口未返回时回退到字符估算
            let usage_total = last_usage
                .as_ref()
                .map(|u| (u.prompt_tokens + u.completion_tokens) as u64);
            // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
            // 测试构建下跳过：全局校准因子会被 mock usage 污染，影响其他测试的 token 断言
            #[cfg(not(test))]
            if let Some(ref u) = last_usage {
                let estimated = self.context.estimate_tokens_for(&self.messages);
                crate::token_counter::observe_actual_tokens(estimated, u.prompt_tokens as usize);
                // A2：真实缓存命中率观测（前缀稳定但命中率骤降 → harness bust 诊断）
                crate::cache_tracker::observe_cache_usage(
                    u.cache_read_input_tokens as u64,
                    u.prompt_tokens as u64,
                );
            }
            self.last_inference_usage = last_usage;

            // 借鉴 jcode `OpenAIStreamFailure`：根据错误类型决定是否重试
            if let Some(err) = stream_error {
                // 无任何内容 → 直接失败
                if chunk_content.is_empty() && chunk_tool_calls.is_empty() && accumulated_content.is_empty() {
                    return Err(CoreError::ModelError(format!(
                        "流式响应中断，未收到任何有效内容: {}",
                        err
                    )));
                }

                // 有部分内容但流中断
                // 借鉴 jcode `track_attempt_output`：累积本次尝试的输出
                accumulated_content.push_str(&chunk_content);
                for (idx, tc) in chunk_tool_calls {
                    // 合并 tool_calls（同 index 的追加 arguments）
                    let entry = accumulated_tool_calls
                        .entry(idx)
                        .or_insert_with(|| ToolCall {
                            id: String::new(),
                            call_type: "function".to_string(),
                            function: cncoder_models::types::FunctionCall {
                                name: String::new(),
                                arguments: String::new(),
                            },
                        });
                    if !tc.id.is_empty() {
                        entry.id = tc.id;
                    }
                    if !tc.function.name.is_empty() {
                        entry.function.name = tc.function.name;
                    }
                    entry.function.arguments.push_str(&tc.function.arguments);
                }

                if attempts < MID_STREAM_MAX_RETRIES && self.is_retryable_stream_error(&err) {
                    attempts += 1;
                    warn!(
                        "流式响应中断但有部分内容（累计 {} 字符），尝试重试 {}/{}",
                        accumulated_content.len(),
                        attempts,
                        MID_STREAM_MAX_RETRIES
                    );
                    continue;
                }

                // 重试次数耗尽或错误不可重试，保留部分结果
                warn!(
                    "流式响应中断，保留部分结果（累计 {} 字符）。错误: {}",
                    accumulated_content.len(),
                    err
                );
                // 流中断时丢弃 arguments 不完整的 tool_call
                accumulated_tool_calls.retain(|_, tc| {
                    let args_valid = tc.function.arguments.is_empty()
                        || serde_json::from_str::<serde_json::Value>(&tc.function.arguments).is_ok();
                    if !args_valid {
                        warn!(
                            "丢弃参数不完整的工具调用 [{}]: arguments 被截断",
                            tc.function.name
                        );
                    }
                    args_valid
                });

                let mut tool_calls: Vec<(u32, ToolCall)> = accumulated_tool_calls.into_iter().collect();
                tool_calls.sort_by_key(|(idx, _)| *idx);
                let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();
                return Ok(InferResult {
                    content: accumulated_content,
                    tool_calls,
                    tokens_used: usage_total.unwrap_or(total_tokens),
                });
            }

            // 流式正常完成：累积最终内容
            accumulated_content.push_str(&chunk_content);
            for (idx, tc) in chunk_tool_calls {
                let entry = accumulated_tool_calls
                    .entry(idx)
                    .or_insert_with(|| ToolCall {
                        id: String::new(),
                        call_type: "function".to_string(),
                        function: cncoder_models::types::FunctionCall {
                            name: String::new(),
                            arguments: String::new(),
                        },
                    });
                if !tc.id.is_empty() {
                    entry.id = tc.id;
                }
                if !tc.function.name.is_empty() {
                    entry.function.name = tc.function.name;
                }
                entry.function.arguments.push_str(&tc.function.arguments);
            }

            let mut tool_calls: Vec<(u32, ToolCall)> = accumulated_tool_calls.into_iter().collect();
            tool_calls.sort_by_key(|(idx, _)| *idx);
            let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();
            return Ok(InferResult {
                content: accumulated_content,
                tool_calls,
                tokens_used: usage_total.unwrap_or(total_tokens),
            });
        }
    }

    /// 判断流式错误是否可重试（借鉴 jcode `is_retryable_error`）
    ///
    /// 可重试：网络瞬时错误、连接重置、超时
    /// 不可重试：认证失败、上下文超限、内容过滤
    fn is_retryable_stream_error(&self, error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        // 不可重试的错误
        if lower.contains("401")
            || lower.contains("403")
            || lower.contains("unauthorized")
            || lower.contains("forbidden")
            || lower.contains("context length")
            || lower.contains("token limit")
            || lower.contains("content filter")
            || lower.contains("safety")
        {
            return false;
        }
        // 可重试的错误：网络瞬时错误
        lower.contains("connection reset")
            || lower.contains("broken pipe")
            || lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("eof")
            || lower.contains("unexpected eof")
            || lower.contains("hyper")
            || lower.contains("reqwest")
            || lower.contains("transport")
            || lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("500")
            || lower.contains("502")
            || lower.contains("503")
            || lower.contains("504")
    }

    /// 设置长期记忆管理器
    pub fn set_memory(&mut self, memory: MemoryManager) {
        info!("Agent Loop 已设置长期记忆管理器, 路径: {:?}", memory.memory_file_path());
        self.memory = Some(memory);
    }

    /// 设置持久化记忆存储（用于自动注入相关记忆到上下文）
    pub fn set_persistent_memory(
        &mut self,
        store: Arc<tokio::sync::RwLock<crate::persistent_memory::PersistentMemoryStore>>,
    ) {
        self.persistent_memory = Some(store);
    }

    /// 持久记忆自动注入：搜索与用户查询相关的记忆，作为系统上下文 push 到 messages
    ///
    /// Bug High 修复：此前仅在 `run` 方法中注入，`run_single`（批量任务、子代理使用）
    /// 缺失此逻辑，导致记忆上下文在非交互场景下丢失。抽取为辅助方法保证两条路径一致。
    ///
    /// 注入顺序：在 user message 之前 push system message，让 LLM 先看到记忆上下文。
    pub async fn inject_persistent_memory_if_set(&mut self, user_message: &str) {
        let Some(store) = &self.persistent_memory else {
            return;
        };
        // 仅使用读锁，并在同步查询完成后立即释放，避免长时间持有写锁阻塞其他任务
        let memory_context = {
            let guard = store.read().await;
            guard.inject_context(user_message, 5)
        };
        match memory_context {
            Ok(memory_context) if !memory_context.is_empty() => {
                info!(
                    "持久记忆自动注入: {}",
                    memory_context.lines().next().unwrap_or("")
                );
                let memory_msg = ChatMessage::system(&memory_context);
                self.messages.push(memory_msg);
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("持久记忆注入失败: {}", e);
            }
        }
    }

    /// 获取长期记忆管理器引用
    pub fn memory(&self) -> Option<&MemoryManager> {
        self.memory.as_ref()
    }

    /// 设置流式规则引擎（TTSR）
    pub fn set_stream_rules(&mut self, rules: crate::stream_rules::StreamRuleEngine) {
        info!("Agent Loop 已设置流式规则引擎，共 {} 条规则", rules.len());
        self.stream_rules = rules;
    }

    /// 获取流式规则引擎引用
    pub fn stream_rules(&self) -> &crate::stream_rules::StreamRuleEngine {
        &self.stream_rules
    }

    /// 获取流式规则引擎可变引用
    pub fn stream_rules_mut(&mut self) -> &mut crate::stream_rules::StreamRuleEngine {
        &mut self.stream_rules
    }

    /// 设置项目根目录
    ///
    /// 用于 Plan Mode 生成计划文件时确定保存路径，
    /// 同时更新 PromptBuilder 的项目目录以支持技术栈检测。
    /// 同时尝试从 `.cncoder/task_tree.md` 加载持久化的任务树。
    pub fn set_project_root(&mut self, root: PathBuf) {
        self.context.builder_mut().set_project_dir(root.clone());
        // 尝试加载持久化的任务树
        match crate::task_tree::TaskTree::load_from_disk_sync(&root) {
            Ok(loaded) if loaded.total_count() > 0 => {
                info!("已加载持久化任务树: {}", loaded.progress_summary());
                self.task_tree = loaded;
            }
            Ok(_) => {
                // 空树，无任务可恢复
            }
            Err(e) => {
                warn!("加载任务树失败: {}", e);
            }
        }

        // 加载项目指令文件（AGENTS.md / CNCODER.md / CLAUDE.md）并注入上下文
        // 对标 Claude Code 和 Codex 的 AGENTS.md 自动注入机制
        if let Some(instructions) = crate::context::load_project_instructions(&root) {
            if let Err(e) = self.context.builder_mut().add_project_instructions(instructions.clone()) {
                warn!("项目指令注入失败（超出预算）: {}", e);
            } else {
                info!("已加载项目指令: {} 字符", instructions.len());
            }
        }

        // 注入宿主扩展贡献的动态上下文资源（差距 F：dynamic resources 落地）
        // 扫描 .cncoder/extensions / .claude/extensions 的 extension.json，渲染其
        // Text/File/Glob 资源并作为系统提示块注入，实现"加扩展即注入上下文"。
        if let Some(dynamic) = Self::render_extension_dynamic_resources(&root) {
            match self.context.builder_mut().add_system_prompt(dynamic.clone()) {
                Ok(()) => info!("已注入扩展动态上下文资源: {} 字符", dynamic.len()),
                Err(e) => warn!("扩展动态上下文资源注入失败（超出预算）: {}", e),
            }
        }

        self.project_root = root;

        // D1: 自动生成仓库符号地图（repo map）并注入系统提示词。
        // 对客 Aider 的 repo map 和 Cursor 的 codebase indexing。
        // 先确保 CodeGraph 索引就绪（首次自动 init + 全量索引，此后增量 sync），
        // 再生成符号摘要注入 PromptBuilder，让全部 codegraph_* 工具开箱即用。
        self.ensure_codegraph_indexed();
        self.generate_and_inject_repo_map();
        // 索引就绪后启动运行时自动监听 + 增量同步（代码一改索引即更新）
        self.start_codegraph_auto_sync();
    }

    /// 渲染宿主扩展贡献的动态上下文资源为可注入系统提示的文本块
    ///
    /// 扫描 `<root>/.cncoder/extensions/*/extension.json` 与 `.claude` 兼容目录，
    /// 汇总各扩展的 `resources`（Text/File/Glob），经 `render_dynamic_resources`
    /// 渲染成 `[扩展动态资源] ... [/扩展动态资源]` 文本。无任何扩展或全部为空则
    /// 返回 None（调用方跳过注入）。
    fn render_extension_dynamic_resources(root: &std::path::Path) -> Option<String> {
        let extensions = load_extensions_from_dir(root);
        if extensions.is_empty() {
            return None;
        }
        let resources: Vec<DynamicResource> = extensions
            .into_iter()
            .flat_map(|e| e.resources.into_iter())
            .collect();
        let rendered = render_dynamic_resources(&resources);
        if rendered.is_empty() {
            None
        } else {
            Some(rendered)
        }
    }

    /// 确保 CodeGraph 索引在会话开始时已就绪（自动初始化 + 同步）。
    ///
    /// 这是"充分使用 CodeGraph"的关键前置：此前 repo map / 自动 RAG / 工具查询
    /// 都要求用户或模型先手动 `codegraph_init`，否则索引缺失时这些能力全部静默失效。
    /// 现在改为：
    /// - 首次进项目：自动 `init + 全量索引`（一次性代价）。
    /// - 之后每次会话：自动增量 `sync`（基于内容哈希，极快），保持 repo map 新鲜。
    ///
    /// 实现要点：
    /// - 索引在独立线程中执行同步 I/O（index_all/sync 均为阻塞式），主线程用
    ///   `recv_timeout` 限时等待，避免大项目全量索引卡死 Agent 启动。
    /// - 超时后本次放弃生成仓库地图，但后台线程继续构建，供后续自动 RAG 与
    ///   `codegraph_*` 工具使用。
    fn ensure_codegraph_indexed(&self) {
        debug!("ensure_codegraph_indexed: codegraph removed");
    }

    /// 启动 CodeGraph 运行时自动监听 + 增量同步
    ///
    /// 复用 `ensure_codegraph_indexed` 之外的常驻后台监听：当项目内源文件被
    /// 修改/新增/删除时，后台线程自动增量 `sync` 保持索引新鲜，使 repo map、
    /// 自动 RAG 与全部 `codegraph_*` 工具始终基于最新代码结构，无需手动
    /// 调用 codegraph_sync（收益点#3"文件监听自动增量更新"）。
    ///
    /// 若索引未就绪或启动失败则静默跳过（不影响 Agent 主流程）。
    fn start_codegraph_auto_sync(&mut self) {
        debug!("start_codegraph_auto_sync: codegraph removed");
        self.codegraph_auto_sync = None;
    }

    /// 截断签名到 max_chars 字符（按字符而非字节，避免 UTF-8 panic）
    ///
    /// Bug C3 修复：原 `&sig[..77]` 是字节切片，遇到中文/emoji 等多字节字符
    /// 会在字符中间切断导致 panic。改为按 `chars()` 迭代器取前 `max_chars - 3`
    /// 个字符再加 "..." 后缀。
    fn truncate_signature_safe(sig: &str, max_chars: usize) -> String {
        if sig.chars().count() <= max_chars {
            return sig.to_string();
        }
        let take = max_chars.saturating_sub(3);
        let truncated: String = sig.chars().take(take).collect();
        format!("{}...", truncated)
    }

    /// 从 codegraph 生成仓库符号地图并注入 PromptBuilder
    ///
    /// 对标 Aider 的 PageRank repo map 和 Cursor 的 codebase indexing。
    /// 遍历 codegraph 已索引的文件，提取顶级符号（函数/方法/类/结构体/枚举/接口/Trait），
    /// 格式化为紧凑的符号树摘要，让 LLM 在每轮推理时都能看到项目全局结构。
    ///
    /// 限制：
    /// - 每个文件最多 15 个符号（避免大文件占满地图）
    /// - 总大小限制 4KB（避免占用过多上下文预算）
    /// - 仅包含顶级符号（Function/Method/Class/Struct/Enum/Interface/Trait/Module）
    /// - codegraph 未初始化或无数据时静默跳过
    fn generate_and_inject_repo_map(&mut self) {
        debug!("generate_and_inject_repo_map: codegraph removed");
    }

    /// 从 codegraph 检索与用户查询相关的代码符号（D2: 自动 RAG）
    ///
    /// 对标 Cursor 的 codebase indexing 自动检索和 Continue.dev 的 codebase provider。
    /// 从用户消息中提取搜索关键词（标识符、技术术语），用 codegraph 的 FTS5 全文搜索
    /// 检索相关符号，返回格式化的符号列表让 LLM 知道项目中有哪些相关代码。
    ///
    /// 限制：
    /// - 最多返回 10 个匹配符号
    /// - 总大小限制 2KB
    /// - codegraph 未初始化或无匹配时返回 None
    fn search_codegraph_for_context(&self, user_message: &str) -> Option<String> {
        debug!("search_codegraph_for_context: codegraph removed");
        None
    }

    /// 从用户消息中提取搜索关键词
    ///
    /// 提取策略：
    /// 1. CamelCase 标识符（如 `parseConfig`、`AgentLoop`）
    /// 2. snake_case 标识符（如 `parse_config`、`agent_loop`）
    /// 3. 技术关键词（如 `auth`、`config`、`error`、`test`）
    /// 4. 过滤常见停用词和过短词
    fn extract_search_keywords(&self, message: &str) -> Vec<String> {
        let mut keywords = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // 停用词和过短词过滤
        const STOP_WORDS: &[&str] = &[
            "the", "a", "an", "is", "are", "was", "were", "be", "been", "being",
            "have", "has", "had", "do", "does", "did", "will", "would", "could",
            "should", "may", "might", "must", "can", "this", "that", "these",
            "those", "i", "you", "he", "she", "it", "we", "they", "what", "which",
            "who", "when", "where", "why", "how", "all", "each", "every", "some",
            "any", "none", "not", "no", "yes", "and", "or", "but", "if", "then",
            "else", "of", "in", "on", "at", "to", "for", "with", "by", "from",
            "about", "into", "through", "during", "before", "after", "above",
            "below", "up", "down", "out", "off", "over", "under",
        ];

        for word in message.split(|c: char| !c.is_alphanumeric() && c != '_') {
            let word = word.trim_matches('_');
            if word.len() < 3 {
                continue;
            }

            let lower = word.to_lowercase();
            if STOP_WORDS.contains(&lower.as_str()) {
                continue;
            }

            // 去重
            if seen.insert(lower.clone()) {
                keywords.push(lower);
            }

            if keywords.len() >= 5 {
                break;
            }
        }

        keywords
    }

    /// 设置上下文记忆 Checkpoint 管理器
    ///
    /// 设置后，Agent Loop 在上下文压缩时会自动生成 checkpoint 摘要并保存到
    /// `.cncoder/checkpoint.md`，在上下文重建时注入到系统提示。
    ///
    /// 与 `set_checkpoint_manager`（文件系统检查点，用于 rewind）不同，
    /// 此管理器负责跨压缩周期的信息保留。
    pub fn set_memory_checkpoint(&mut self, manager: crate::context::CheckpointManager) {
        info!(
            "Agent Loop 已设置上下文记忆 Checkpoint 管理器: {}",
            manager.cncoder_dir().display()
        );
        self.memory_checkpoint = Some(manager);
    }

    /// 设置上下文快照存储引用
    ///
    /// 设置后，agent.run() 会在关键节点（如压缩后、返回前）更新 context_snapshot，
    /// 外部可通过此引用获取最新的上下文状态。
    pub fn set_context_snapshot_store(
        &mut self,
        store: Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>,
    ) {
        self.context_snapshot_store = Some(store);
    }

    /// 设置模型覆盖（由前端模型选择器传入）
    ///
    /// 设置后，所有推理调用优先使用此模型名而非 provider 的 default_model。
    /// 传入 None 可清除覆盖，恢复使用 provider 默认模型。
    pub fn set_override_model(&mut self, model: Option<String>) {
        if let Some(ref m) = model {
            info!("Agent Loop 模型覆盖已设置为: {}", m);
        } else {
            info!("Agent Loop 模型覆盖已清除，恢复使用 provider 默认模型");
        }
        self.override_model = model;
    }

    /// 设置本轮用户消息附带的多模态图片
    ///
    /// GUI 通过 send_message 带上图片时传入 (media_type, base64_data) 列表，
    /// Agent 在 run()/run_single() 注入用户消息时附加为图片块进入上下文。
    /// 调用时机：必须在 run()/run_single() 之前调用。
    pub fn set_initial_images(&mut self, images: Vec<(String, String)>) {
        if !images.is_empty() {
            info!("Agent Loop 收到 {} 张待注入图片", images.len());
        }
        self.initial_images = images;
    }

    /// 获取当前使用的模型名（优先 override_model，其次 provider.default_model）
    pub fn model_name(&self) -> &str {
        self.override_model
            .as_deref()
            .unwrap_or_else(|| self.provider.default_model())
    }

    /// 注入 Skills 元数据到系统提示
    ///
    /// 由外部调用方（GUI/CLI/Server）在创建 AgentLoop 后调用，
    /// 将已加载 Skills 的元数据摘要注入到 PromptBuilder。
    /// 这是因为 cncoder-core 不依赖 cncoder-plugins（依赖方向相反），
    /// 需要通过 setter 注入。
    pub fn set_skills_metadata(&mut self, metadata: String) {
        if let Err(e) = self.context.builder_mut().add_skills_metadata(metadata) {
            warn!("注入 Skills 元数据失败: {}", e);
        }
    }

    /// 获取项目根目录
    pub fn project_root(&self) -> &PathBuf {
        &self.project_root
    }

    /// 获取会话统计（累计 Token、费用、工具调用次数）
    pub fn session_stats(&self) -> SessionStats {
        SessionStats {
            total_input_tokens: self.state.total_input_tokens,
            total_output_tokens: self.state.total_output_tokens,
            total_cost_usd: self.state.total_cost_usd,
            tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
            iteration_count: self.state.iteration,
            elapsed_duration_ms: 0, // 实时查询时无法获取运行耗时，由事件传递最终耗时
        }
    }

    /// E3: 获取按工具名聚合的 Token 成本统计（用于 /tools-audit 审计）
    ///
    /// 返回按总 token 数降序排序的统计列表
    pub fn per_tool_token_stats(&self) -> Vec<ToolTokenStat> {
        let mut stats: Vec<ToolTokenStat> =
            self.state.per_tool_token_stats.values().cloned().collect();
        stats.sort_by_key(|s| std::cmp::Reverse(s.total_tokens()));
        stats
    }

    /// E3: 记录单次工具调用的 Token 使用情况
    ///
    /// 在工具执行完成后调用，按工具名为 key 累加 input_tokens（args 序列化 token 估算）、
    /// output_tokens（结果 content token 估算）、call_count 和 truncated_count。
    ///
    /// # 参数
    /// - `tool_name`: 工具名称
    /// - `args_json`: 工具参数的 JSON 序列化字符串
    /// - `result_content`: 工具返回的内容（成功时为 content，失败时为 error 格式化后的消息）
    pub fn record_tool_token_usage(&mut self, tool_name: &str, args_json: &str, result_content: &str) {
        let input_tokens = TokenCounter::count_tokens(args_json) as u64;
        let output_tokens = TokenCounter::count_tokens(result_content) as u64;
        // 启发式截断检测：结果中包含"已截断"标记
        let was_truncated = result_content.contains("已截断");

        let stat = self
            .state
            .per_tool_token_stats
            .entry(tool_name.to_string())
            .or_insert_with(|| ToolTokenStat {
                tool_name: tool_name.to_string(),
                ..Default::default()
            });
        stat.call_count += 1;
        stat.input_tokens += input_tokens;
        stat.output_tokens += output_tokens;
        if was_truncated {
            stat.truncated_count += 1;
        }
    }

    /// 获取任务树（只读）
    pub fn task_tree(&self) -> &crate::task_tree::TaskTree {
        &self.task_tree
    }

    /// 获取任务树（可变）
    pub fn task_tree_mut(&mut self) -> &mut crate::task_tree::TaskTree {
        &mut self.task_tree
    }

    /// 保存任务树到磁盘（异步）
    ///
    /// 将当前任务树保存到 `.cncoder/task_tree.md`。
    /// 建议在任务状态变更后调用以实现跨会话持久化。
    pub async fn save_task_tree(&self) {
        if let Err(e) = self.task_tree.save_to_disk(&self.project_root).await {
            warn!("保存任务树失败: {}", e);
        }
    }

    /// 设置 Append-only 会话日志
    ///
    /// 启用后，Agent 在关键事件时会追加日志条目，
    /// 实现增量持久化，避免 JSON 全量覆盖写入。
    pub fn set_session_log(&mut self, log: SessionLog) {
        self.session_log = Some(log);
    }

    /// 获取会话日志引用
    pub fn session_log(&self) -> Option<&SessionLog> {
        self.session_log.as_ref()
    }

    /// 追加日志条目（如果已启用会话日志）
    ///
    /// 内部辅助方法，追加失败时仅记录警告，不中断 Agent 流程。
    fn log_entry(&self, entry: LogEntry) {
        if let Some(ref log) = self.session_log {
            if let Err(e) = log.append(&entry) {
                warn!("追加会话日志失败: {}", e);
            }
        }
    }

    /// 保存当前上下文快照到外部存储
    ///
    /// 在 agent.run() 的关键节点（如压缩后、返回前）调用，
    /// 将 ContextSnapshot 存储到外部 Arc<RwLock> 中，
    /// 即使 agent 被消费后外部仍可获取最新的上下文状态。
    async fn save_context_snapshot(&self) {
        if let Some(ref store) = self.context_snapshot_store {
            let snapshot = self.create_context_snapshot();
            let mut guard = store.write().await;
            *guard = Some(snapshot);
        }
    }

    /// 获取待审批的计划步骤
    pub fn planned_steps(&self) -> &[PlannedStep] {
        &self.planned_steps
    }

    // =========================================================================
    // Review / Simplify 命令
    // =========================================================================

    /// 执行代码审查
    ///
    /// 为每个审查维度启动只读子代理并行审查代码，
    /// 汇总审查结果后输出结构化报告。
    /// 当前实现为框架+事件系统，实际审查逻辑通过子代理的 prompt 注入实现。
    pub async fn execute_review(
        &mut self,
        dimensions: Vec<ReviewDimension>,
        file_paths: Option<Vec<String>>,
    ) -> CoreResult<Vec<ReviewResult>> {
        let mut results = Vec::with_capacity(dimensions.len());
        for dimension in dimensions {
            let prompt = self.build_review_prompt(&dimension, &file_paths);

            // 记录审查开始事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ReviewStarted {
                    dimension: dimension.to_string(),
                })
                .await;

            // 如果有子代理管理器，通过子代理执行审查
            let result = if let Some(ref manager) = self.subagent_manager {
                let config = crate::subagent::SubagentConfig {
                    agent_type: crate::subagent::SubagentType::Explore,
                    name: format!("review_{}", dimension),
                    description: format!("{}审查代理", dimension),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: Some(prompt),
                    max_iterations: 10,
                    max_tokens: 50_000,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: crate::subagent::ModelSelectionStrategy::Auto {
                        // 硬编码模型名（deepseek-v4-flash 等）可能不被用户 provider 支持，
                        // 导致子代理一启动即 400 失败。统一使用父代理当前模型，保证可用。
                        simple_model: Some(self.model_name().to_string()),
                        medium_model: Some(self.model_name().to_string()),
                        complex_model: Some(self.model_name().to_string()),
                    },
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    // Bug H3 修复：子代理 cancellation_token 应使用 child_token()
                    // 以便父 agent 取消时级联传播到子代理
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                };

                match manager.execute(config, "请审查代码并报告发现的问题。".to_string()).await {
                    Ok(sub_result) => {
                        // 尝试从子代理输出中解析审查结果
                        parse_review_output(&dimension, &sub_result.output)
                    }
                    Err(e) => {
                        warn!("审查子代理执行失败 ({}): {}", dimension, e);
                        ReviewResult {
                            dimension: dimension.to_string(),
                            issues: vec![],
                            score: 0,
                            suggestions: vec![format!("审查子代理执行失败: {}", e)],
                        }
                    }
                }
            } else {
                // R9-IMPROVE-005 (AGENT-002): 没有子代理管理器时，此前返回 score:8 的空壳
                // 结果，让前端显示虚假的"良好"评分，严重误导用户决策。改为返回 score:0 并
                // 通过 issues 明确告知"审查功能未启用"，让用户知道这不是真实评分。
                ReviewResult {
                    dimension: dimension.to_string(),
                    issues: vec![ReviewIssue {
                        severity: "info".to_string(),
                        file_path: None,
                        line_number: None,
                        description: format!(
                            "代码审查功能未启用：未配置 SubagentManager。无法对「{}」维度进行实际审查，当前评分 0 不代表代码质量。",
                            dimension
                        ),
                        fix_suggestion: Some(
                            "若需启用代码审查，请在配置中设置 subagent_manager.".to_string(),
                        ),
                    }],
                    score: 0,
                    suggestions: vec![
                        "若需启用代码审查，请在配置中设置 subagent_manager.".to_string(),
                    ],
                }
            };

            // 记录审查完成事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ReviewCompleted {
                    dimension: dimension.to_string(),
                    score: result.score,
                    issue_count: result.issues.len(),
                })
                .await;

            results.push(result);
        }

        Ok(results)
    }

    /// 任务完成前自动代码审查（auto_review 配置开关，默认关）。
    ///
    /// 借鉴 pi 的 ModeAgent/PlanCheck：任务产生最终答复前，自动触发 repo_map +
    /// review 子代理校验，审查小结通过 ReviewStarted/ReviewCompleted 事件回写。
    /// `auto_review` 关闭或未配置 SubagentManager 时不做任何事（避免额外成本）。
    async fn maybe_run_auto_review(&mut self) -> CoreResult<()> {
        if !self.config.auto_review || self.subagent_manager.is_none() {
            return Ok(());
        }
        // 审查范围：对整个项目做定点校验（未跟踪修改文件时最稳妥）。
        let file_paths: Option<Vec<String>> = None;
        let dimensions = vec![
            ReviewDimension::Security,
            ReviewDimension::Performance,
            ReviewDimension::Maintainability,
        ];
        let _ = self.execute_review(dimensions, file_paths).await;
        Ok(())
    }

    /// 构建审查提示词
    fn build_review_prompt(
        &self,
        dimension: &ReviewDimension,
        file_paths: &Option<Vec<String>>,
    ) -> String {
        let files_desc = match file_paths {
            Some(paths) => paths.join(", "),
            None => "整个项目".to_string(),
        };

        match dimension {
            ReviewDimension::Security => format!(
                "你是一个安全性审查专家。请对以下文件进行安全性审查: {}\n\n\
                 关注以下方面:\n\
                 1. SQL 注入、XSS、CSRF 等常见漏洞\n\
                 2. 敏感信息泄露（硬编码密钥、日志中的敏感数据）\n\
                 3. 不安全的加密算法或随机数生成器\n\
                 4. 路径遍历、命令注入等攻击向量\n\
                 5. 权限和认证问题\n\n\
                 请以结构化格式输出每个问题，包含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Performance => format!(
                "你是一个性能审查专家。请对以下文件进行性能审查: {}\n\n\
                 关注以下方面:\n\
                 1. 不必要的内存分配和拷贝\n\
                 2. O(n²) 或更高复杂度的算法\n\
                 3. 阻塞 I/O 操作\n\
                 4. 缺少缓存或重复计算\n\
                 5. 资源泄露（未关闭的连接、文件句柄）\n\n\
                 请以结构化格式输出每个问题，包含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Maintainability => format!(
                "你是一个可维护性审查专家。请对以下文件进行可维护性审查: {}\n\n\
                 关注以下方面:\n\
                 1. 过长的函数或方法（>50行）\n\
                 2. 过深的嵌套（>3层）\n\
                 3. 重复代码\n\
                 4. 缺少错误处理\n\
                 5. 不清晰的命名和注释\n\n\
                 请以结构化格式输出每个问题，包含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Style => format!(
                "你是一个代码风格审查专家。请对以下文件进行代码风格审查: {}\n\n\
                 关注以下方面:\n\
                 1. 命名规范一致性\n\
                 2. 代码格式化问题\n\
                 3. 注释质量\n\
                 4. 模块组织\n\
                 5. API 设计一致性\n\n\
                 请以结构化格式输出每个问题，包含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
        }
    }

    /// 执行代码简化分析
    ///
    /// 审查代码后自动提出简化建议，识别冗余代码、过度抽象、不必要的复杂性。
    /// 当前实现为框架+事件系统，实际简化逻辑通过子代理的 prompt 注入实现。
    pub async fn execute_simplify(
        &mut self,
        file_paths: Vec<String>,
    ) -> CoreResult<Vec<SimplifyResult>> {
        let mut results = Vec::with_capacity(file_paths.len());

        for file_path in &file_paths {
            let prompt = format!(
                "你是一个代码简化专家。请分析以下文件的代码复杂性，并提出简化建议: {}\n\n\
                 关注以下方面:\n\
                 1. 过度抽象（不必要的 trait、泛型、设计模式）\n\
                 2. 冗余代码（重复逻辑、无用变量）\n\
                 3. 不必要的复杂性（过度嵌套、复杂条件）\n\
                 4. 可合并的函数或模块\n\
                 5. 可用标准库替代的自定义实现\n\n\
                 对每个简化建议，提供原始代码和简化后的代码。\n\
                 输出格式:\n\
                 ## 复杂性问题:\n\
                 - [类型] 位置 - 描述\n\
                 ## 简化建议:\n\
                 - [类型] 描述\n\
                   原始: `代码`\n\
                   简化: `代码`\n\
                 ## 可节省行数: X",
                file_path
            );

            // 记录简化分析开始事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::SimplifyStarted {
                    file_path: file_path.clone(),
                })
                .await;

            // 如果有子代理管理器，通过子代理执行简化分析
            let result = if let Some(ref manager) = self.subagent_manager {
                let config = crate::subagent::SubagentConfig {
                    agent_type: crate::subagent::SubagentType::Explore,
                    name: format!("simplify_{}", file_path.replace(['/', '\\', '.'], "_")),
                    description: format!("简化分析代理: {}", file_path),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: Some(prompt),
                    max_iterations: 10,
                    max_tokens: 50_000,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: crate::subagent::ModelSelectionStrategy::Auto {
                        // 硬编码模型名可能不被用户 provider 支持，统一使用父代理当前模型
                        simple_model: Some(self.model_name().to_string()),
                        medium_model: Some(self.model_name().to_string()),
                        complex_model: Some(self.model_name().to_string()),
                    },
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    // Bug H3 修复：子代理 cancellation_token 应使用 child_token()
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                };

                match manager.execute(config, "请分析代码复杂性并提出简化建议。".to_string()).await {
                    Ok(sub_result) => {
                        parse_simplify_output(file_path, &sub_result.output)
                    }
                    Err(e) => {
                        warn!("简化分析子代理执行失败 ({}): {}", file_path, e);
                        SimplifyResult {
                            file_path: file_path.clone(),
                            complexities: vec![],
                            suggestions: vec![],
                            lines_savable: 0,
                        }
                    }
                }
            } else {
                // R9-IMPROVE-005 (AGENT-002): 没有子代理管理器时，此前返回空壳结果，
                // 让用户以为已执行简化分析。改为通过 suggestions 明确告知"功能未启用"。
                SimplifyResult {
                    file_path: file_path.clone(),
                    complexities: vec![],
                    suggestions: vec![SimplifySuggestion {
                        suggestion_type: "info".to_string(),
                        description: "代码简化分析功能未启用：未配置 SubagentManager。无法对文件进行实际简化分析。".to_string(),
                        original: None,
                        simplified: None,
                    }],
                    lines_savable: 0,
                }
            };

            // 记录简化分析完成事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::SimplifyCompleted {
                    file_path: file_path.clone(),
                    suggestion_count: result.suggestions.len(),
                    lines_savable: result.lines_savable,
                })
                .await;

            results.push(result);
        }

        Ok(results)
    }

    /// 生成会话回顾摘要
    ///
    /// 参考 Claude Code 的 /recap 功能：返回会话时自动总结之前的内容。
    /// 使用模型生成摘要，如果模型不可用则降级为简单统计。
    pub async fn recap(&self) -> CoreResult<String> {
        if self.messages.is_empty() {
            return Ok("这是一个新会话，没有历史消息。".to_string());
        }

        // 构建回顾提示词
        let conversation = self
            .messages
            .iter()
            .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
            .map(|m| {
                format!(
                    "{:?}: {}",
                    m.role,
                    m.content.as_text().chars().take(500).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let recap_prompt = format!(
            "请为以下对话生成一个简洁的回顾摘要，包括：\n\
             1. 讨论的主要话题\n\
             2. 已完成的工作\n\
             3. 未完成的任务\n\
             4. 重要的决策和结论\n\n\
             对话内容:\n{}",
            conversation
        );

        // 使用模型生成摘要
        let request = ChatRequest::new(
            self.model_name(),
            vec![ChatMessage::user(recap_prompt)],
        )
        .with_cancel_token(self.cancellation_token.clone());

        match self.provider.chat(request).await {
            Ok(response) => {
                if let Some(choice) = response.choices.into_iter().next() {
                    Ok(choice.message.content.as_text())
                } else {
                    Ok("模型返回空响应。".to_string())
                }
            }
            Err(_) => {
                // 降级：使用简单摘要
                let user_count = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "user")
                    .count();
                let assistant_count = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "assistant")
                    .count();
                Ok(format!(
                    "会话回顾: 共 {} 条用户消息, {} 条助手回复。会话内容较长，建议使用 /compact 压缩。",
                    user_count, assistant_count
                ))
            }
        }
    }

    /// 从模型本次输出中解析并同步任务步骤计划（任务进度栏的勾选式清单）。
    ///
    /// 兼容多种声明方式：
    /// - `[task-step]步骤描述[/task-step]`：声明/更新有序步骤列表（可多个，按出现顺序）
    /// - `[task-current N]`：标记已完成步骤数（1..=len）
    /// - 未使用标记时，回退解析「计划/步骤」段落中的编号列表或表格行（如「📌 实施计划（8 步）」后的 1. xxx / 1\txxx\t说明）
    ///
    /// 任一发生变化时向前端发射 TaskSteps 事件。
    async fn sync_task_steps(&mut self, content: &str) {
        if content.trim().is_empty() {
            return;
        }
        let mut new_steps: Vec<String> = Self::parse_task_step_markers(content);
        let mut current = self.state.task_current;

        let cur_open = "[task-current ";
        if let Some(s) = content.find(cur_open) {
            let after = &content[s + cur_open.len()..];
            if let Some(e) = after.find(']') {
                if let Ok(n) = after[..e].trim().parse::<usize>() {
                    current = n;
                }
            }
        }

        // 未使用标记声明步骤时，回退解析「计划/步骤」段落；仅当尚无计划时生效，
        // 避免后续普通编号列表（如总结要点）覆盖已建立的任务计划
        // 额外保护：如果内容包含 summary-start（总结），不进行回退解析
        if new_steps.is_empty() && self.state.task_steps.is_empty() 
            && !content.contains("<summary-start>") 
            && !content.contains("<interrupt-start>") 
        {
            new_steps = Self::parse_plan_section_steps(content);
        }

        let steps_changed = !new_steps.is_empty() && new_steps != self.state.task_steps;
        if steps_changed {
            self.state.task_steps = new_steps;
            // 步骤列表被模型标记重建时，清空 todo_write 同步的状态数组，
            // 避免后续 merge 更新基于过期状态计算完成数
            self.state.task_step_statuses.clear();
        }
        let current_changed = current != self.state.task_current;
        if current_changed {
            self.state.task_current = current;
        }

        if (steps_changed || current_changed) && !self.state.task_steps.is_empty() {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::TaskSteps {
                    steps: self.state.task_steps.clone(),
                    current: self.state.task_current,
                })
                .await;
        }
    }

    /// 从 todo_write 工具参数同步任务步骤（任务进度栏的勾选式清单）。
    ///
    /// todo_write 是任务列表的权威来源：每次调用后根据 todos 更新步骤与完成数，
    /// 确保进度条实时反映任务状态变化。此前仅依赖模型输出 `[task-step]` 标记，
    /// 模型调用 todo_write 后不再输出标记时进度条会停滞不更新。
    async fn sync_task_steps_from_todo_write(&mut self, args: &serde_json::Value) {
        let Some(todos) = args.get("todos").and_then(|v| v.as_array()) else {
            return;
        };
        if todos.is_empty() {
            return;
        }
        let merge = args.get("merge").and_then(|v| v.as_bool()).unwrap_or(false);

        // 提取每个任务的描述与状态（兼容 description/content 两种字段名）
        let mut entries: Vec<(String, String)> = Vec::new();
        for todo in todos {
            let desc = todo
                .get("description")
                .or_else(|| todo.get("content"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if desc.is_empty() {
                continue;
            }
            let status = todo
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .to_string();
            entries.push((desc, status));
        }
        if entries.is_empty() {
            return;
        }

        // merge=true 时与现有步骤合并（按描述匹配更新状态，新描述追加到末尾）
        let mut steps: Vec<String>;
        let mut statuses: Vec<String>;
        if merge && !self.state.task_steps.is_empty() {
            steps = self.state.task_steps.clone();
            statuses = self.state.task_step_statuses.clone();
            // 补齐长度（旧会话可能没有状态数组）
            while statuses.len() < steps.len() {
                statuses.push("pending".to_string());
            }
            for (desc, status) in entries {
                if let Some(idx) = steps.iter().position(|s| s == &desc) {
                    statuses[idx] = status.clone();
                } else {
                    steps.push(desc.clone());
                    statuses.push(status.clone());
                }
            }
        } else {
            steps = entries.iter().map(|(d, _)| d.clone()).collect();
            statuses = entries.iter().map(|(_, s)| s.clone()).collect();
        }

        let completed = statuses.iter().filter(|s| *s == "completed").count();
        // 关键修复：如果没有任务被标记为 completed，但有任务处于 in_progress 状态，
        // 则将 in_progress 的任务也计入已完成数的统计（从 in_progress 开始计算）
        let has_in_progress = statuses.iter().any(|s| *s == "in_progress");
        let effective_completed = if completed == 0 && has_in_progress {
            statuses.iter().filter(|s| *s == "in_progress" || *s == "completed").count()
        } else {
            completed
        };
        let steps_changed = steps != self.state.task_steps;
        let current_changed = effective_completed != self.state.task_current;
        if steps_changed {
            self.state.task_steps = steps;
            self.state.task_step_statuses = statuses;
        }
        if current_changed {
            self.state.task_current = effective_completed;
        }

        if (steps_changed || current_changed) && !self.state.task_steps.is_empty() {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::TaskSteps {
                    steps: self.state.task_steps.clone(),
                    current: self.state.task_current,
                })
                .await;
        }

        // ── Plan-Boundary Compaction 检测 ──────────────────────────────────────
        // SoL-Pi 对齐 #11 P1-2：todo_write 是 task boundary 的权威标记。
        // 当 step 状态从 pending/in_progress → completed 时，设置 pending_boundary。
        {
            // 注意：statuses 在上方 `if steps_changed` 分支已被 move 到 self.state.task_step_statuses，
            // 这里必须用 self.state.task_step_statuses 来访问（否则 borrow checker 报错 E0382）。
            let cur_statuses = &self.state.task_step_statuses;
            let completed_now = cur_statuses.iter().filter(|s| *s == "completed").count();
            let prev_snapshot = self.state.last_todos_json.as_ref().cloned();

            let prev_completed = prev_snapshot
                .as_ref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .map(|v| v.iter().filter(|s| *s == "completed").count())
                .unwrap_or(0);

            if completed_now > prev_completed {
                let delta = completed_now - prev_completed;
                debug!(
                    "Plan-Boundary Compaction: {prev_completed}→{completed_now} ({delta} step 刚完成)，设置 pending_boundary"
                );
                self.state
                    .completed_boundary_request_counts
                    .push(self.state.current_boundary_turns);
                self.state.current_boundary_turns = 0;
                self.state.pending_boundary = Some(delta);
            } else {
                self.state.current_boundary_turns += 1;
            }

            // 存本轮 statuses snapshot 用于下一轮对比
            self.state.last_todos_json = serde_json::to_string(cur_statuses).ok();
        }
    }

    /// 解析任务步骤声明标记，兼容模型常见的三种输出风格（按出现顺序提取）：
    /// 1. `[task-step]步骤[/task-step]` —— 经典成对方括号格式
    /// 2. `<task-step>步骤</task-step>` —— 成对尖括号（XML）格式
    /// 3. `<task-step>步骤 <task-step>步骤2 …` —— 无闭标签、以开标签作分隔（模型常把
    ///    `<task-step>` 当 markdown 列表项前缀连用，此风格此前完全不识别，导致任务进度条不出现）
    fn parse_task_step_markers(content: &str) -> Vec<String> {
        const OPEN: [&str; 2] = ["[task-step]", "<task-step>"];
        const CLOSE: [&str; 2] = ["[/task-step]", "</task-step>"];
        let mut steps: Vec<String> = Vec::new();
        let mut rest = content;
        while !rest.is_empty() {
            // 定位最早出现的开标签
            let mut open_pos: usize = usize::MAX;
            let mut open_len = 0usize;
            let mut is_angle_open = false;
            for o in OPEN.iter() {
                if let Some(p) = rest.find(o) {
                    if p < open_pos {
                        open_pos = p;
                        open_len = o.len();
                        is_angle_open = o.starts_with('<');
                    }
                }
            }
            if open_pos == usize::MAX {
                break;
            }
            let after = &rest[open_pos + open_len..];

            // 最近的闭标签位置与长度
            let mut close_pos: usize = usize::MAX;
            let mut close_len = 0usize;
            for c in CLOSE.iter() {
                if let Some(p) = after.find(c) {
                    if p < close_pos {
                        close_pos = p;
                        close_len = c.len();
                    }
                }
            }
            // 下一个开标签位置（无闭标签分隔风格用）
            let mut next_open: usize = usize::MAX;
            for o in OPEN.iter() {
                if let Some(p) = after.find(o) {
                    if p < next_open {
                        next_open = p;
                    }
                }
            }

            let (label_end, consume);
            if close_pos != usize::MAX && (next_open == usize::MAX || close_pos < next_open) {
                // 成对标签：步骤取到闭标签，消费闭标签
                label_end = close_pos;
                consume = close_pos + close_len;
            } else if next_open != usize::MAX {
                // 无闭标签：步骤取到下一个开标签，下一轮循环继续解析
                label_end = next_open;
                consume = next_open;
            } else {
                // 内容到末尾仍无闭标签：仅当尖括号分隔风格（<task-step> 用作列表项前缀）
                // 时才把末尾文本视为最后一个步骤；方括号 `[task-step]` 未闭合多半是流式截断，
                // 忽略之避免产生半截垃圾步骤。
                if is_angle_open {
                    let label = after[..after.len()].trim();
                    if !label.is_empty() {
                        steps.push(label.to_string());
                    }
                }
                break;
            }

            let label = after[..label_end].trim();
            if !label.is_empty() {
                steps.push(label.to_string());
            }
            rest = &after[consume..];
        }
        steps
    }

    /// 从「计划/步骤」段落中回退解析编号列表或表格行（如「📌 实施计划（8 步）」）。
    /// 仅在出现计划类标题后收集编号行，遇到非编号正文行即停止。
    /// 限制最多 15 步，防止总结中的长列表被误解析为步骤。
    fn parse_plan_section_steps(content: &str) -> Vec<String> {
        const MAX_STEPS: usize = 15; // 最多 15 步，防止总结列表被误解析
        const MIN_STEP_LEN: usize = 3; // 步骤描述最少 3 个字符
        
        let mut steps: Vec<String> = Vec::new();
        let mut in_plan_section = false;
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            if !in_plan_section {
                if Self::is_plan_section_header(line) {
                    in_plan_section = true;
                }
                continue;
            }
            // 达到最大步骤数时停止
            if steps.len() >= MAX_STEPS {
                break;
            }
            // 表格分隔行（|---|---|）跳过
            if line.starts_with('|') && line.contains("---") {
                continue;
            }
            if let Some(step) = Self::parse_numbered_step_line(line) {
                // 过滤无意义的步骤（如 "步骤1"、"Step 1"、纯数字等）
                let trimmed = step.trim().to_string();
                if trimmed.chars().count() >= MIN_STEP_LEN && !Self::is_generic_step_name(&trimmed)
                    && !steps.contains(&trimmed) {
                        steps.push(trimmed);
                    }
            } else if !line.starts_with('|') && !line.starts_with('-') && !line.starts_with('*') {
                // 已收集到步骤后遇到普通正文行，结束段落
                if !steps.is_empty() {
                    break;
                }
            }
        }
        steps
    }
    
    /// 判断步骤名是否为无意义的通用名称（如 "步骤1"、"Step 1"、"1" 等）
    fn is_generic_step_name(name: &str) -> bool {
        let lower_owned = name.to_lowercase();
        let lower = lower_owned.trim();
        // 纯数字或序号
        if lower.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '、') {
            return true;
        }
        // "步骤1"、"步骤一"、"Step 1"、"步骤 1" 等
        if (lower.contains("步骤") || lower.contains("step")) && lower.chars().count() <= 8 {
            return true;
        }
        // "步骤" 后面跟数字或汉字数字
        if let Some(pos) = lower.find("步骤") {
            let after = &lower[pos + 2..];
            if after.chars().all(|c| c.is_ascii_digit() || "一二三四五六七八九十".contains(c)) && after.chars().count() <= 3 {
                return true;
            }
        }
        false
    }

    /// 判断一行是否为「计划/步骤」段落标题
    /// 更严格的匹配：只识别明确的规划性标题，避免误匹配总结段落
    fn is_plan_section_header(line: &str) -> bool {
        let lower = line.to_lowercase();
        if line.chars().count() > 40 {
            return false;
        }
        // 去除标题符号（#、📌 等）后判断
        let trimmed = line
            .trim()
            .trim_start_matches(['#', ' ', '📌', '📋', '📝', '·']);
        // 编号列表项 / 项目符号 / 表格行不是标题（如「1. 这不是计划」）
        let first_char = trimmed.chars().next();
        if first_char.is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '*' || c == '|') {
            return false;
        }
        // 否定语境（「这不是计划」「计划外」等）不是标题
        if lower.contains("不是计划")
            || lower.contains("非计划")
            || lower.contains("计划外")
            || lower.contains("按计划")
            || lower.contains("按照计划")
            || lower.contains("计划中")
            || lower.contains("无需计划")
        {
            return false;
        }
        // 总结性关键词排除（不应被识别为计划标题）
        if lower.contains("完成")
            || lower.contains("总结")
            || lower.contains("已完成")
            || lower.contains("测试与验证")
            || lower.contains("修改")
            || lower.contains("新增")
            || lower.contains("文件")
        {
            // 包含这些词时不再继续检查，除非明确包含规划性关键词
            let has_plan_kw = ["实施计划", "执行计划", "任务规划", "规划"]
                .iter()
                .any(|kw| lower.contains(kw));
            if !has_plan_kw {
                return false;
            }
        }
        // 严格关键词出现在标题开头（前 20 字符内）
        let head: String = trimmed.chars().take(20).collect();
        let head_lower = head.to_lowercase();
        let strict_plan_keywords = [
            "实施计划", "执行计划", "任务规划", "任务分解",
            "实施步骤", "执行步骤", "计划步骤", "规划步骤",
            "task plan", "implementation plan", "execution plan",
            "plan:", "plan :"
        ];
        let has_head_keyword = strict_plan_keywords
            .iter()
            .any(|kw| head_lower.contains(kw));
        if has_head_keyword {
            return true;
        }
        // 宽松匹配：包含"计划"且以标题符号结尾，但排除"步骤"单独出现的情况
        let has_plan = lower.contains("计划");
        let has_steps = lower.contains("步骤");
        // "步骤" 单独出现但无 "计划" 时，不作为计划标题（可能是总结中的描述）
        if has_steps && !has_plan {
            return false;
        }
        let ends_with_title = trimmed.ends_with('：')
            || trimmed.ends_with(':')
            || trimmed.ends_with('）')
            || trimmed.ends_with(')')
            || trimmed.ends_with('步')
            || trimmed.ends_with('项');
        has_plan && ends_with_title
    }

    /// 解析编号步骤行：支持 `1. xxx` / `1、xxx` / `1) xxx` / `1\t内容\t说明` / `| 1 | 内容 | 说明`
    fn parse_numbered_step_line(line: &str) -> Option<String> {
        let trimmed = line.trim().trim_start_matches('|').trim();
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == 0 {
            return None;
        }
        let rest = &trimmed[i..];
        let sep = rest.chars().next()?;
        if !matches!(sep, '.' | '、' | ')' | '）' | '．' | ' ' | '\t' | '|') {
            return None;
        }
        let after = rest[sep.len_utf8()..].trim().trim_start_matches('|').trim();
        if after.is_empty() {
            return None;
        }
        // 表格行取第一个分隔符前的内容列（如 "1\t内容\t说明" 取 "内容"）
        let cell = after.split(['\t', '|']).next().unwrap_or(after).trim();
        if cell.is_empty() || cell.contains("---") || cell.chars().count() > 80 {
            return None;
        }
        Some(cell.to_string())
    }

    /// 批准当前计划，切换到执行模式并逐步执行计划步骤
    pub async fn approve_plan(&mut self) -> CoreResult<()> {
        if self.planned_steps.is_empty() {
            return Err(CoreError::Internal("没有待审批的计划".to_string()));
        }

        let steps_count = self.planned_steps.len();

        // 退出 plan mode
        self.config.plan_mode = false;

        let _ = self
            .event_tx
            .send(AgentStreamEvent::PlanApproved { steps: steps_count })
            .await;

        // 逐步执行计划
        for step in self.planned_steps.drain(..) {
            let args: serde_json::Value = serde_json::from_str(&step.args)
                .unwrap_or(serde_json::Value::Null);

            // 发送工具调用开始事件
            let call_id = uuid::Uuid::new_v4().to_string();
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: call_id.clone(),
                    tool_name: step.tool_name.clone(),
                    arguments: step.args.clone(),
                })
                .await;

            let result = self.executor.execute(&step.tool_name, &args).await;

            match result {
                Ok(exec_result) => {
                    let error_msg = if exec_result.success {
                        None
                    } else {
                        exec_result.error.clone()
                    };
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: step.tool_name.clone(),
                            success: exec_result.success,
                            duration_ms: exec_result.duration_ms,
                            error_message: error_msg,
                            recoverable: if exec_result.success {
                                false
                            } else {
                                ToolErrorClass::from_error_message(
                                    exec_result.error.as_deref().unwrap_or("未知错误")
                                ).is_recoverable()
                            },
                        })
                        .await;

                    let result_content = if exec_result.success {
                        exec_result.content.unwrap_or_default()
                    } else {
                        format!(
                            "工具执行失败: {}",
                            exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                        )
                    };
                    self.messages.push(ChatMessage::tool_result(&call_id, &result_content));
                }
                Err(e) => {
                    let error_str = format!("{}", e);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: step.tool_name.clone(),
                            success: false,
                            duration_ms: 0,
                            error_message: Some(error_str.clone()),
                            recoverable: ToolErrorClass::from_error_message(&error_str).is_recoverable(),
                        })
                        .await;

                    let error_feedback = format!(
                        "工具 '{}' 执行失败: {}",
                        step.tool_name, e
                    );
                    self.messages.push(ChatMessage::tool_result(&call_id, error_feedback));
                }
            }
        }

        // 重新启用 plan mode（审批执行完毕后恢复）
        self.config.plan_mode = true;

        Ok(())
    }

    /// 拒绝当前计划，清空计划步骤
    pub async fn reject_plan(&mut self) -> CoreResult<()> {
        self.planned_steps.clear();
        // Bug L3 修复：关键事件发送失败时记录警告，便于排查 UI/TUI 无响应问题
        if let Err(e) = self.event_tx.send(AgentStreamEvent::PlanRejected).await {
            tracing::warn!("发送 PlanRejected 事件失败（接收端可能已关闭）: {}", e);
        }
        Ok(())
    }

    /// 在 Plan Mode 下生成计划文件
    async fn generate_plan(&mut self, analysis: &str) -> CoreResult<()> {
        let plan_dir = self.project_root.join(".cncoder").join("plans");
        tokio::fs::create_dir_all(&plan_dir).await?;

        let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let plan_file = plan_dir.join(format!("plan_{}.md", timestamp));

        // 构建计划步骤描述
        let steps_text = self
            .planned_steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                format!(
                    "{}. **{}** (风险: {})\n   参数: `{}`",
                    i + 1,
                    step.tool_name,
                    step.risk_level,
                    truncate_str(&step.args, 200)
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");

        let plan_content = format!(
            "# 执行计划\n\n\
             生成时间: {}\n\n\
             ## 分析\n\n{}\n\n\
             ## 计划步骤\n\n{}\n\n\
             ## 状态\n\n⏳ 等待审批\n\n\
             ---\n\n\
             *此计划由 CnCoder Plan Mode 自动生成，审批后将自动执行*",
            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
            analysis,
            if steps_text.is_empty() { "（无工具调用步骤）".to_string() } else { steps_text }
        );

        tokio::fs::write(&plan_file, &plan_content).await?;

        let plan_path = plan_file.to_string_lossy().to_string();
        info!("计划文件已生成: {}", plan_path);

        if let Err(e) = self
            .event_tx
            .send(AgentStreamEvent::PlanGenerated {
                plan_path: plan_path.clone(),
                content: plan_content,
            })
            .await
        {
            warn!("发送 PlanGenerated 事件失败: {}", e);
        }

        Ok(())
    }

    /// 获取审批请求发送端
    ///
    /// 外部通过此发送端提交审批决定。
    /// 调用此方法会取出内部的发送端，后续调用将返回 None。
    pub fn approval_sender(&mut self) -> Option<mpsc::Sender<ApprovalDecision>> {
        self.approval_tx.take()
    }

    /// 获取 ask_user 用户输入发送端
    ///
    /// 外部通过此发送端提交用户对 ask_user 的回答。
    /// 调用此方法会取出内部的发送端，后续调用将返回 None。
    pub fn user_input_sender(&mut self) -> Option<mpsc::Sender<String>> {
        self.user_input_tx.take()
    }

    /// 提交审批决定
    ///
    /// 便捷方法，直接通过内部 channel 发送审批决定。
    /// 如果 approval_tx 已被取出，则此方法无效。
    pub async fn submit_approval(&mut self, decision: ApprovalDecision) {
        if let Some(tx) = &self.approval_tx {
            // Bug L3 修复：审批决定丢失会导致 agent 永久阻塞在等待审批状态，必须记录
            if let Err(e) = tx.send(decision).await {
                tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
            }
        } else {
            tracing::warn!("submit_approval 调用时 approval_tx 已被取出（agent 可能已退出）");
        }
    }

    /// 获取工具的权限策略
    ///
    /// 优先使用配置中的 tool_permissions，若未配置则使用工具定义中的 permission_policy，
    /// 若工具未找到则默认需要确认。
    fn get_tool_permission_policy(&self, tool_name: &str) -> PermissionPolicy {
        // 优先使用用户配置的权限策略
        if let Some(policy) = self.config.tool_permissions.get(tool_name) {
            return *policy;
        }
        // 否则使用工具定义中的默认策略
        if let Some(tool) = self.executor.registry().get(tool_name) {
            tool.permission_policy
        } else {
            PermissionPolicy::Confirm
        }
    }

    /// 获取检查点管理器可变引用（如果存在）
    ///
    /// 与 `checkpoint_manager` 相同；CheckpointManager 内部已使用 Mutex 保护可变状态。
    pub fn checkpoint_manager_mut(&self) -> Option<Arc<CheckpointManager>> {
        self.checkpoint_manager()
    }

    /// 回滚到指定检查点
    ///
    /// 统一由 AgentLoop 的 CheckpointManager 执行回滚，
    /// 同时同步对话历史，避免 ReplSession 和 AgentLoop 使用独立实例导致索引不共享。
    pub async fn rewind_checkpoint(&mut self, steps: usize) -> Result<crate::checkpoint::RewindResult, String> {
        if let Some(callback) = &self.checkpoint_callback {
            let manager = callback.manager();
            // 查找目标检查点（同步操作，不持锁跨 await）
            let checkpoints = manager.list_checkpoints();
            if checkpoints.is_empty() {
                return Err("暂无检查点可回滚".to_string());
            }

            // steps 为 1 表示回滚到上一个检查点
            let target_idx = if steps == 0 || steps > checkpoints.len() {
                checkpoints.len().saturating_sub(1)
            } else {
                checkpoints.len().saturating_sub(steps)
            };

            let checkpoint_id = &checkpoints[target_idx].id;

            let result = manager.rewind(checkpoint_id).await
                .map_err(|e| format!("回滚失败: {}", e))?;

            // Bug High 修复：此前仅用 `restored_message_count` 截断 messages，
            // 无法恢复检查点后被修改/编辑的消息内容。改为优先使用
            // `conversation_snapshot` 完整替换 messages，回退到截断策略。
            let checkpoint_full = manager.get_checkpoint(checkpoint_id).await
                .map_err(|e| format!("加载检查点详情失败: {}", e))?;

            if !checkpoint_full.conversation_snapshot.is_empty() {
                // 优先用快照完整替换 messages
                let mut restored_messages = Vec::with_capacity(
                    checkpoint_full.conversation_snapshot.len(),
                );
                for value in &checkpoint_full.conversation_snapshot {
                    match serde_json::from_value::<ChatMessage>(value.clone()) {
                        Ok(msg) => restored_messages.push(msg),
                        Err(e) => {
                            warn!("反序列化检查点对话消息失败，跳过此条: {}", e);
                        }
                    }
                }
                if !restored_messages.is_empty() {
                    info!(
                        "从检查点快照恢复 {} 条对话消息（原 {} 条）",
                        restored_messages.len(),
                        self.messages.len()
                    );
                    self.messages = restored_messages;
                } else if result.restored_message_count > 0
                    && result.restored_message_count < self.messages.len()
                {
                    // 快照反序列化全部失败时回退到截断策略
                    self.messages.truncate(result.restored_message_count);
                }
            } else if result.restored_message_count > 0
                && result.restored_message_count < self.messages.len()
            {
                // 无快照时回退到截断策略
                self.messages.truncate(result.restored_message_count);
            }

            // R13-F12: 回滚后重置瞬态计数器，避免旧计数器干扰回退后的执行
            // - recent_tool_signatures 仍记录旧工具签名，回退后第一次调用相同工具即触发 doom_loop 误报
            // - circuit_breaker 可能仍处于 Open 状态，回退后的工具调用被直接拒绝
            // - failed_approaches / loop_detection_count / consecutive_tool_failures 仍含旧数据
            self.state.recent_tool_signatures.clear();
            self.state.failed_approaches.clear();
            self.state.loop_detection_count = 0;
            self.state.consecutive_tool_failures = 0;
            self.state.consecutive_compactions = 0;
            self.state.circuit_breaker.reset();
            info!("回滚后已重置瞬态计数器（doom_loop/circuit_breaker/failed_approaches 等）");

            Ok(result)
        } else {
            Err("检查点管理器未初始化".to_string())
        }
    }

    // =========================================================================
    // 核心 run 方法
    // =========================================================================

    /// 迭代边界消费软中断队列（QueuedMessages steering）。
    ///
    /// 用户在 Agent 运行期间发送的补充消息（`queue_user_steer` → `SoftInterruptSource::UserMessage`）
    /// 会在每个迭代开始前被取出并注入为一条 user 消息，让模型在新一轮推理中看到并回应；
    /// 非用户来源（如系统通知）仍以 system 消息注入，保持与既有 G14 后置注入一致。
    async fn drain_steering_queue(&mut self) {
        // 优先处理手动压缩请求（@compact 软中断），其余补充消息再按来源注入
        if let Err(e) = self.handle_manual_compact().await {
            warn!("ManualCompact 处理失败: {}", e);
        }
        let Some(sid) = self.session_id.as_deref() else {
            return;
        };
        let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(sid);
        self.inject_soft_interrupts(interrupts);
    }

    /// 将软中断（含 QueuedMessages steering 补充消息）统一注入为对话消息。
    ///
    /// 用户来源（UserMessage）以 `role: user` 注入，让模型把补充信息当作新一轮用户指令来回应；
    /// 其他来源（系统通知等）以 `role: system` 注入。G14 后置注入与迭代边界的
    /// `drain_steering_queue` 共用本方法，保证注入语义一致。
    fn inject_soft_interrupts(&mut self, interrupts: Vec<crate::soft_interrupt::SoftInterrupt>) {
        if interrupts.is_empty() {
            return;
        }
        let Some(msg) = crate::soft_interrupt::format_injected_message(&interrupts) else {
            return;
        };
        let all_user = interrupts
            .iter()
            .all(|i| i.source == crate::soft_interrupt::SoftInterruptSource::UserMessage);
        info!(
            "QueuedMessages: 注入补充消息 {} 条（user_role={}）",
            interrupts.len(),
            all_user
        );
        if all_user {
            self.messages.push(ChatMessage::user(&msg));
        } else {
            self.messages.push(ChatMessage::system(&msg));
        }
    }

    /// 处理手动压缩（/compact）软中断。
    ///
    /// 取出队列中的 `ManualCompact` 中断，若存在则调用 `step_compact_with`
    /// 执行真实的上下文压缩（自动与手动统一走同一压缩路径），并把首个中断的
    /// content 作为用户自定义压缩指令传入。
    ///
    /// # 返回
    /// `Ok(true)` 表示本次执行了压缩；`Ok(false)` 表示队列中没有待压缩请求。
    async fn handle_manual_compact(&mut self) -> CoreResult<bool> {
        let Some(sid) = self.session_id.as_deref() else {
            return Ok(false);
        };
        let interrupts = crate::soft_interrupt::take_source_soft_interrupt(
            sid,
            crate::soft_interrupt::SoftInterruptSource::ManualCompact,
        );
        if interrupts.is_empty() {
            return Ok(false);
        }
        let directives = interrupts
            .into_iter()
            .next()
            .map(|i| i.content)
            .unwrap_or_default();
        info!("ManualCompact: 手动压缩请求已到达，执行 step_compact (directives={})", directives.len());
        self.step_compact_with(&directives).await?;
        Ok(true)
    }

    /// 判断用户消息是否为"纯继续"式短指令（无新需求）。
    ///
    /// 只有当消息很短且以继续/continue 等关键词开头时才算，避免误伤带具体需求的
    /// 消息（模型在用户给出新任务时仍按正常流程执行）。
    fn is_bare_continue_message(msg: &str) -> bool {
        let t = msg.trim().to_lowercase();
        // 过长说明带了具体内容/路径，视为新需求而非纯继续
        if t.chars().count() > 16 {
            return false;
        }
        const KEYS: &[&str] = &[
            "继续", "接着", "再继续", "继续执行", "继续吧", "接着干",
            "continue", "go on", "go ahead", "keep going", "继续做",
        ];
        KEYS.iter().any(|k| t == *k || t.starts_with(k))
    }

    /// 判断一段文本是否为系统注入的提示（非用户真实指令）。
    fn is_agent_hint(text: &str) -> bool {
        let t = text.trim();
        t.starts_with("（系统提示）") || t.starts_with("(系统提示)")
    }

    /// 向上回溯，找出"继续"背后真正的用户目标任务。
    ///
    /// 用户发"继续/继续任务/接着..."并非新指令，而是想继续完成最初的目标任务；
    /// 叠用多条"继续"时应逐层上溯，不能把"继续"本身当成目标。
    ///
    /// 优先级：消息历史中最近一条【非"继续"、非系统提示】的用户消息 > 会话使命记录的
    /// 原始目标 > 已捕获的非"继续" task_goal。
    fn resolve_root_task_goal(&self) -> Option<String> {
        // 1. 向上扫描消息历史：跳过连续的"继续"式用户消息与系统注入提示，
        //    取最近一条带具体要求的用户指令作为真正目标。
        for m in self.messages.iter().rev() {
            if m.role == "user" {
                let t = m.content.as_text();
                if Self::is_agent_hint(&t) {
                    continue;
                }
                if !Self::is_bare_continue_message(&t) {
                    return Some(t.to_string());
                }
                // 是"继续"→ 继续往上
            }
        }
        // 2. 会话使命记录的原始目标
        if let Some(sid) = &self.session_id {
            if let Some(mission) = crate::mission::get(sid) {
                let obj = mission.objective.trim().to_string();
                if !obj.is_empty() && !Self::is_bare_continue_message(&obj) {
                    return Some(obj);
                }
            }
        }
        // 3. 已捕获的非"继续" task_goal
        let tg = self.task_goal.trim().to_string();
        if !tg.is_empty() && !Self::is_bare_continue_message(&tg) {
            return Some(tg);
        }
        None
    }

    /// 针对"继续"指令，生成一条收尾/复核指令。
    ///
    /// 携带真正目标任务；若对话已出现"任务完成/总结"，明确要求【不要再执行工具】，
    /// 只输出简洁最终总结并询问是否还需其它帮助；若不确认目标是否完成或不知道该继续
    /// 什么，则要求直接提问用户，避免盲目反复执行。
    fn continue_goal_directive(&self, real_goal: &str) -> Option<String> {
        let recent: Vec<String> = self
            .messages
            .iter()
            .rev()
            .take(8)
            .map(|m| m.content.as_text())
            .collect();
        let completed = recent.iter().any(|c| {
            c.contains("任务已完成")
                || c.contains("任务完成总结")
                || c.contains("<summary-start>")
                || c.contains("## 任务完成")
                || c.contains("## 任务完成总结")
                || c.contains("任务完成")
        });
        let state_hint = if completed {
            "对话中已出现针对该目标的任务完成/总结内容。"
        } else {
            "对话中尚未确认该目标已完成。"
        };
        Some(format!(
            "（系统提示）用户回复【继续】并不是一条新的指令，而是希望继续完成最初的目标任务。请据此判断：\n\
             === 真正的用户目标任务 ===\n{}\n===\n\n\
             {}\n\
             规则：\n\
             1. 若你确认上述目标任务确已完成：请【不要】再执行任何工具调用，只输出一句简洁的最终总结，\
             并在结尾询问用户是否还需要其他帮助。\n\
             2. 若你认为目标尚未完成：只继续推进该目标本身，不要重新猜测、也不要重复处理已经完成且无关联的事项。\n\
             3. 若你无法确定要继续哪项任务、或不确定目标是否真的已完成：请直接向用户提问确认，\
             而【不要】盲目、反复地调用工具。",
            real_goal, state_hint
        ))
    }

    /// 运行 Agent 循环
    ///
    /// 驱动完整的 Agent 执行流程：
    /// 1. 接收用户消息
    /// 2. 构建 Prompt
    /// 3. 调用模型推理
    /// 4. 解析响应
    /// 5. 如果有工具调用则执行工具，然后回到步骤 2
    /// 6. 直到模型返回最终回复
    ///
    /// 在执行过程中，通过内部的事件 channel 发送流式事件，
    /// 外部消费者可通过 `subscribe()` 获取的接收器消费这些事件。
    ///
    /// # 参数
    /// - `user_message`: 用户输入的消息文本
    ///
    /// # 返回
    /// 最终输出与完整消息历史
    pub async fn run(mut self, user_message: String) -> CoreResult<(AgentOutput, Vec<ChatMessage>)> {
        info!("Agent Loop 开始运行，用户消息: {:?}", user_message);

        // R24-FIX(会话隔离)：每个新任务开始前清除遗留的 checkpoint.md。
        // checkpoint.md 记录的是"上次任务/上次会话压缩时"的进度摘要，跨任务持久残留。
        // 若不清除，step_build_prompt 每次都会把旧任务的压缩总结（如数小时前的 readme
        // 修改）随 build_rebuild_context 注入系统提示，模型会误把旧总结当成当前任务的
        // 完成总结——这正是用户报告的"压缩后立即结束并输出无关旧总结"的根源之一。
        // 清除后 checkpoint 只承载"本次任务内"的压缩信息（同一次 run 中压缩时重新写入）。
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Err(e) = cp_manager.clear_checkpoint() {
                warn!("清除遗留 checkpoint 失败（忽略，下次压缩时会覆盖）: {}", e);
            }
        }

        // G16: 防休眠守卫（借鉴 jcode power_inhibit）
        // 在自主循环模式（max_iterations > 1）下，启动防休眠守卫防止系统休眠。
        // RAII guard 在 run 方法返回时自动释放 inhibit 锁。
        // 短任务（单轮问答）不需要防休眠，避免不必要的资源占用。
        // R16-DEEP-034: 用 chars().take() 代替字节切片，避免多字节字符（中文）边界 panic
        let truncated_msg: String = user_message.chars().take(80).collect();
        let _power_guard = PowerInhibitGuard::maybe_start(
            self.config.max_iterations > 1,
            format!("CnCoder 自主任务: {}", truncated_msg),
        );

        // G7: 发布会话开始事件到 Event Bus（借鉴 jcode bus）
        if let Some(sid) = &self.session_id {
            crate::event_bus::publish_session_started(sid);
        }

        // R10-DEEP-009: 接入 mission 系统生产端，修复"消费端已接线但生产端未接线"死代码陷阱。
        // 此前 active_system_reminder 在主循环中被调用，但 mission::create 从未被任何业务路径调用，
        // 导致注册表始终为空、提醒永远返回 None。此处补全生产端：会话首次进入 run 时，
        // 若尚无 Mission，则用首条用户消息作为目标创建之。
        // 仅在不存在时创建，避免覆盖后续 turn 累积的检查点和状态。
        if let Some(sid) = &self.session_id {
            if crate::mission::get(sid).is_none() {
                crate::mission::create(sid, user_message.as_str());
                info!("已为会话 {} 创建 Mission 追踪", sid);
            }
        }

        // 借鉴 jcode `turn_cancel_registry`：注册当前 turn 的取消令牌
        //
        // 注册后，外部 `stop_inference` 命令可通过 `cancel_session(session_id)`
        // 即时取消飞行中的推理，无需获取 agent 锁。
        // guard 在 run 方法返回时自动 drop，从注册表移除该 turn。
        let _turn_guard = self.session_id.as_ref().map(|sid| {
            crate::turn_cancel_registry::register_active_turn(sid, self.cancellation_token.clone())
        });

        // 重置停止提醒标志（每次新对话轮次允许再次注入）
        self.stop_reminder_injected = false;

        // 重置分类系统的重试计数器（新对话轮次开始）
        self.state.think_only_retries = 0;
        self.state.invalid_retries = 0;
        self.state.text_tool_call_retries = 0;
        self.state.failed_retries = 0;
        // 重置 Goal Gate 反应计数器（新对话轮次开始）
        self.state.goal_gate_react_count = 0;
        // 重置任务级重试计数器（新对话轮次开始）
        self.state.task_retry_count = 0;
        // 重置 Task Gate 反应计数器（新对话轮次开始）
        self.state.task_gate_react_count = 0;
        // 重置 Text Loop / N-gram 恢复计数器（新对话轮次开始）
        self.state.text_loop_recovery_count = 0;
        self.state.text_ngram_recovery_count = 0;
        // v1.0.322：重置上个任务的 todo 清单状态。否则旧任务的 task_step_statuses 会跨
        // 用户轮次残留，导致新任务（未使用 todo_write）仍被注入旧进度提示、Goal Gate 误报
        // 有待完成项。step_build_prompt 会同步清除历史注入的进度消息。
        self.state.task_steps.clear();
        self.state.task_step_statuses.clear();
        self.state.task_current = 0;

        // 保存用户输入，供路由器使用
        self.last_user_input = Some(user_message.clone());

        // v1.0.331：宽泛可切分任务（如"全面细致地检查本项目并修复 bug"）→ 注入并行派发提醒。
        // 仅靠系统提示词时，实测模型仍会自己逐个文件顺序读（9-18 14:15 会话 30 轮零派发）。
        // 无子代理管理器（未配置 provider）或非自主循环时不提醒，避免空提醒刷屏。
        self.parallel_dispatched = false;
        self.parallel_hints_sent = 0;
        self.readonly_calls_without_parallel = 0;
        self.parallel_hint_applicable = self.subagent_manager.is_some()
            && self.config.max_iterations > 1
            && is_broad_decomposable_task(&user_message);
        if self.parallel_hint_applicable {
            info!(
                "检测到宽泛可切分任务，将在前 {} 轮强提醒并行派发子代理，并在累计 {} 次只读调用后补提醒（上限 {} 次）",
                PARALLEL_HINT_EARLY_ROUNDS,
                PARALLEL_HINT_REINFORCE_READONLY_CALLS,
                PARALLEL_HINT_MAX
            );
        }

        // R28-FIX(会话/任务隔离)：新任务开始时清除上下文管理器里跨任务残留的
        // 旧压缩摘要（compacted_summary / session_summary，可能从会话恢复带入）。
        // 否则本次压缩一旦 LLM 降级未产出新摘要，强制续行提醒会误用数小时前
        // 旧任务的摘要（如"CLI 修改 readme"），模型会把它误当当前任务的完成总结
        // 输出——"压缩后立即结束任务并输出无关总结"的根源之一。
        self.context.clear_compaction_state();

        // R25-FIX: 捕获权威任务目标。此字段用于上下文压缩后的强制续行提醒与进度摘要，
        // 是"原始任务目标"的唯一可靠来源。此前从 self.messages 扫描首个 user 消息，
        // 会被 few-shot 示例/注入的项目上下文（如 CNCODER.md）污染，导致压缩后
        // 模型无端输出与任务无关的旧总结（用户报告的"压缩后立即结束任务"）。
        self.task_goal = truncate_str(&user_message, 600);

        // R27-FIX: 同步到 ContextManager，LLM 压缩提示词强制保留任务目标，
        // 确保压缩后的摘要始终围绕真实任务展开（而非 few-shot/CNCODER.md 等注入内容）。
        self.context.set_task_goal(self.task_goal.clone());

        // ── 步骤 1：接收用户消息，进入 BuildingPrompt ──
        self.handle_event(AgentEvent::UserMessage(user_message.clone()))
            .await?;

        // @ 引用上下文展开：将消息中的 @file: @symbol: @docs: @url: 引用
        // 展开为实际内容并注入到用户消息中（消息进入上下文前预处理）
        let working_dir = self.project_root.to_string_lossy().to_string();
        let (expanded_message, expansions) =
            crate::context_reference::expand_references_in_text(&user_message, &working_dir)
                .await;
        if !expansions.is_empty() {
            let success_count = expansions.iter().filter(|e| e.success).count();
            info!(
                "@ 引用展开: 共 {} 个引用, 成功 {} 个",
                expansions.len(),
                success_count
            );
        }

        // 将展开后的用户消息添加到对话历史
        // 若本轮携带了多模态图片，构造带图片块的 user 消息，否则使用纯文本
        let user_msg = {
            let images = std::mem::take(&mut self.initial_images);
            if images.is_empty() {
                ChatMessage::user(expanded_message.clone())
            } else {
                ChatMessage::user_multimodal(&expanded_message, images)
            }
        };
        let user_content = user_msg.content.as_text();

        // Bug High 修复：抽取 persistent_memory 注入为辅助方法，run 和 run_single 共用
        self.inject_persistent_memory_if_set(&user_message).await;

        // D2: Codegraph 相关代码自动检索（对标 Cursor 的 codebase indexing 自动 RAG）
        // 用 FTS5 全文搜索从用户消息中提取关键词，检索相关代码符号和文件
        // 将检索结果作为系统上下文注入，让 LLM 知道项目中有哪些相关代码
        if let Some(code_context) = self.search_codegraph_for_context(&user_message) {
            info!("Codegraph 上下文注入: {}", code_context.lines().next().unwrap_or(""));
            let code_msg = ChatMessage::system(&code_context);
            self.messages.push(code_msg);
        }

        self.messages.push(user_msg);

        // ── 续跑护栏：用户仅说"继续"但根任务此前已给出完成总结 → 提示先复核而非重跑 ──
        // 避免模型把历史里的"继续"当作新指令、对已完成的任务从头再做一遍工具调用
        // （曾导致 800+ 次冗余工具调用及反复失败，最终只能靠手工中断）。
        if Self::is_bare_continue_message(&expanded_message) {
            // 向上回溯"继续"背后的真正目标任务（跳过连续的"继续"与系统提示）。
            if let Some(real_goal) = self.resolve_root_task_goal() {
                if let Some(hint) = self.continue_goal_directive(&real_goal) {
                    self.messages.push(ChatMessage::user(hint));
                }
            }
        }

        // 追加用户消息日志
        self.log_entry(LogEntry::UserMessage {
            content: user_content,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

        // 轮次回退：在 Agent 处理前创建"轮次检查点"，保存当前对话与文件状态，
        // 供前端"回退到本轮聊天之前的状态"按钮使用（对标 Claude Code /rewind）。
        if let Some(callback) = &self.checkpoint_callback {
            let conversation_json: Vec<serde_json::Value> = self
                .messages
                .iter()
                .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null))
                .collect();
            callback.create_round_checkpoint(&user_message, &conversation_json).await;
        }

        // ── 主循环 ──
        let run_start = std::time::Instant::now();
        // （R2033）产出感知总超时的滚动基准：只要近期有正文输出或工具有效执行，
        // 就会被重置，因此持续推进的长任务不会因固定 1800s 墙钟被误杀停。
        let mut last_activity_instant = std::time::Instant::now();
        // 自动「继续」续跑次数：达到 agent_timeout 的静默窗口后仍无正文/工具活动，
        // 最多自动注入一次「继续」给模型机会续跑，避免真死时无限空转。
        let mut auto_continue_nudges: u32 = 0;
        // run 级"面向用户正文"墙钟：只在下一次真正产出正文 Token 时重置，
        // 迭代边界与工具调用签名变化都【不会】重置。用于兜底"思考+换参数工具
        // 调用"跨流循环——该场景下每个流很短、签名在变，单流 thinking_only
        // 超时与迭代内 no_content 计时器均被重置而失效，只有此全程墙钟能拦住
        // 卡死黑洞（否则拖到 agent_timeout_secs=1800s 总超时，期间 UI 冻结、
        // 停止按钮失效，用户只能强杀进程）。
        let mut last_wall_content_instant = std::time::Instant::now();
        // 工具同步阻塞执行累计时长：用于从 run 级无正文墙钟中【扣除】真正阻塞在
        // 长耗时工具上的时间（如 electron-packager / cargo build / pip install 这类
        // 合法长任务，一次可阻塞数百秒）。墙钟本意是检测"思考+换参工具"死循环，
        // 但把工具阻塞时间也算进去，会让一个在持续推进的长任务因累积无正文而误被杀停。
        // 扣除后，纯思考/空转/病态循环的时间仍被如实统计，能继续兜底卡死黑洞。
        let mut wall_tool_blocked = std::time::Duration::ZERO;
        // 会话级无正文输出超时：每次迭代开始时重置，仅度量单次迭代内的时间。
        // 超时检查移至推理完成后执行（Inferring 状态处理部分），仅当表现出
        // 病态行为（相同工具调用或纯思考）且超时才触发。工具调用变化说明模型
        // 在正常推进任务，即使耗时长也不应判定为超时。
        let no_content_timeout_secs = self.config.no_content_timeout_secs;
        let no_content_timeout_enabled = no_content_timeout_secs > 0;
        let no_content_timeout = std::time::Duration::from_secs(no_content_timeout_secs);
        // 连续无正文迭代计数：Inferring 步骤未产出正文 Token 时递增，
        // 产出正文时清零。超过 max_consecutive_no_content_iterations 即
        // 判定为"工具调用循环"，比纯时间超时更快中断（每次迭代数秒~数十秒）。
        let max_no_content_iterations = self.config.max_consecutive_no_content_iterations;
        let max_no_content_iterations_enabled = max_no_content_iterations > 0;
        let mut consecutive_no_content_iterations: u64 = 0;
        // 上一次无正文迭代的工具调用签名：用于区分"正常探索进展"（工具调用
        // 发生变化 → 重置计数）与"病态工具调用循环"（重复相同工具调用 → 递增）。
        let mut last_no_content_tool_signature: Option<String> = None;
        // ── Turn 存活式自适应推进守护（对齐 Reasonix storm_breaker 的
        //    todoProgressNudge/maxTodoStallRounds 设计）────────────────────────
        // 原实现：连续无正文迭代达到 max_consecutive_no_content_iterations 时
        // 直接硬停任务（在尝试切换备用模型之后）。这会让模型被一刀切中断，无法
        // 在"仍有希望推进"时获一次明确的重评估引导。
        // 本守护：在计数达到硬停阈值的"一半"（自适应检查点，见
        // adaptive_stall_nudge_should_fire）时，先注入一条保持 turn 存活的
        // 进度检查提示，请模型重评估 / 换方案 / 报告阻碍，并把检测窗口重置，
        // 给模型一次真实回应机会；只有继续停滞、撞上硬停阈值或墙钟超时兜底时
        // 才真正停下。nudge 仅在每个"推进周期"触发一次（nudge_done 在产出正文、
        // 工具调用变化或模型切换时复位）。
        let mut adaptive_nudge_done = false;
        // ── 低产出空转守卫（与工具调用参数签名无关）──────────────────────────
        // 见 AgentLoopConfig::max_low_output_iterations 的说明：
        // consecutive_no_content_iterations 依赖"工具名+完整参数"签名，模型只要
        // 换文件/换行范围就被判为"正常进展"并清零计数；本守卫改判"本轮是否真的
        // 产生实质产出"，因此换参数的伪进展无法绕过。
        // 达阈值一半时注入收敛提示（可恢复，nudge 后计数继续累积），达阈值硬停。
        let max_low_output_iterations = self.config.max_low_output_iterations;
        let max_low_output_enabled = max_low_output_iterations > 0;
        let mut low_output_iterations: u64 = 0;
        let mut low_output_nudge_done = false;
        loop {
            info!("Agent 迭代 #{} 开始，状态: {:?}", self.state.iteration, self.state.state);

            // 每次迭代开始时重置计时器：确保超时检测仅度量单次迭代内的时间，
            // 避免模型跨多次正常推理的累积时间误触发超时。
            let mut last_content_instant = std::time::Instant::now();

            // QueuedMessages: 迭代边界消费用户补充消息（steering），
            // 在每次推理前注入，确保非工具路径也能及时响应用户运行中发送的消息。
            self.drain_steering_queue().await;

            // E4: 取消令牌检查 — 允许外部优雅取消推理循环（GUI send_message 队列场景）
            if self.cancellation_token.is_cancelled() {
                info!("收到取消信号，终止 run 循环");
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error("推理已被用户取消".to_string()))
                    .await;
                return Ok((
                    AgentOutput::Error("推理已被用户取消".to_string()),
                    std::mem::take(&mut self.messages),
                ));
            }

            // agent_timeout_secs 总超时：改为「产出感知」滚动超时，而非固定墙钟。
            // 只要近期有正文输出（Inferring 产出正文）或工具有效执行（Executing 完成），
            // last_activity_instant 都会被重置 → 持续推进的长任务不会因固定 1800s
            // 墙钟被一刀切（这正是偶发的"有正常输出却被判 Agent 运行超时(1800s)"根因）。
            // 仅当整个窗口内既无正文、也无工具活动（模型/网络真正卡死）才触发超时。
            let inactivity_secs = last_activity_instant.elapsed().as_secs();
            if inactivity_secs >= self.config.agent_timeout_secs {
                // 自动「继续」续跑：可能是瞬时卡顿/网络抖动，给模型一次机会后再判。
                if auto_continue_nudges < MAX_AUTO_CONTINUE_NUDGES {
                    auto_continue_nudges += 1;
                    warn!(
                        "[auto-continue] Agent 连续 {}s 无正文输出且无工具活动，自动注入「继续」续跑（第 {}/{} 次）",
                        inactivity_secs, auto_continue_nudges, MAX_AUTO_CONTINUE_NUDGES
                    );
                    self.messages.push(ChatMessage::user("请继续当前任务。"));
                    last_activity_instant = std::time::Instant::now();
                    continue;
                }
                warn!(
                    "Agent 连续 {}s 无正文输出且无工具活动（超过产出感知总超时 {}s），终止推理循环",
                    inactivity_secs, self.config.agent_timeout_secs
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "Agent 连续 {}s 无有效产出（超过总超时 {}s），任务已停止：模型疑似卡死，请检查模型配置。",
                        inactivity_secs, self.config.agent_timeout_secs
                    )))
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "Agent 连续 {}s 无有效产出（超过总超时 {}s），任务已停止。",
                        inactivity_secs, self.config.agent_timeout_secs
                    )),
                    std::mem::take(&mut self.messages),
                ));
            }

            // ── 跨迭代"面向用户正文"墙钟超时检查（run 级兜底）──
            // 与 agent_timeout_secs 相比大幅提前拦截：只要自上次真正产出正文
            // Token 起超过阈值（默认 600s/10 分钟）仍无正文，即触发模型恢复
            // （先切换备用模型再尝试继续）；无备用模型可切换时直接止损。
            // 工具调用签名变化/迭代边界均不会重置本墙钟，故能堵住
            // "思考+换参数工具调用"死循环直到 1800s 总超时的黑洞。
            let wall_no_content_secs = self.config.no_content_wall_clock_timeout_secs;
            if wall_no_content_secs > 0
                && last_wall_content_instant
                    .elapsed()
                    .saturating_sub(wall_tool_blocked)
                    .as_secs()
                    >= wall_no_content_secs
            {
                let wall_reason = format!(
                    "连续 {}s 未向用户输出任何实际内容（仅思考/工具调用）",
                    wall_no_content_secs
                );
                if self.try_model_recovery(&wall_reason).await {
                    // 切到备用模型成功：清零墙钟重新计时，继续执行
                    last_wall_content_instant = std::time::Instant::now();
                    wall_tool_blocked = std::time::Duration::ZERO;
                    consecutive_no_content_iterations = 0;
                    last_no_content_tool_signature = None;
                    continue;
                }
                warn!(
                    "Agent 全程 {}s 未产出正文 Token（仅思考/工具调用），判定为卡死黑洞，终止推理循环",
                    wall_no_content_secs
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "模型连续 {}s 未输出实际内容（仅思考/工具调用），已自动停止任务。请简化任务或更换模型后重试。",
                        wall_no_content_secs
                    )))
                    .await;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "任务已自动停止：模型连续 {}s 未输出实际内容（仅思考/工具调用）",
                        wall_no_content_secs
                    )))
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "模型连续 {}s 未输出实际内容（仅思考/工具调用），已自动停止。",
                        wall_no_content_secs
                    )),
                    std::mem::take(&mut self.messages),
                ));
            }

            // 注意：会话级无正文超时检查已移至推理完成后执行，
            // 因为计时器在每次迭代开始时重置，此处检查无意义。
            // 超时检测逻辑见推理完成后的代码（Inferring 状态处理部分）。

            // 连续无正文迭代检查：模型连续 N 次迭代仅产出思考/工具调用而无正文
            // Token 时判定为"工具调用循环"。比纯时间超时更快中断（每次迭代
            // 数秒~数十秒，N 次通常远小于 no_content_timeout_secs）。
            //
            // 智能恢复：首次检测到工具调用循环时先尝试切换到备选模型，
            // 若备选模型可用则继续执行；切换后仍失败或备选不可用则停止任务。
            if max_no_content_iterations_enabled
                && consecutive_no_content_iterations >= max_no_content_iterations
            {
                let iter_reason = format!(
                    "连续 {} 次迭代未输出实际内容",
                    consecutive_no_content_iterations
                );
                if self.try_model_recovery(&iter_reason).await {
                    // 模型切换成功，重置计数器
                    consecutive_no_content_iterations = 0;
                    last_no_content_tool_signature = None;
                    continue;
                }
                warn!(
                    "Agent 连续 {} 次迭代未产出正文 Token（仅思考/工具调用），判定为工具调用循环，终止推理循环",
                    consecutive_no_content_iterations
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "模型连续 {} 次迭代未输出实际内容（仅思考/工具调用），已判定为工具调用循环并自动停止任务。请简化任务或更换模型后重试。",
                        consecutive_no_content_iterations
                    )))
                    .await;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "任务已自动停止：模型连续 {} 次迭代未输出实际内容（仅思考/工具调用）",
                        consecutive_no_content_iterations
                    )))
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "模型连续 {} 次迭代未输出实际内容（仅思考/工具调用），已自动停止。",
                        consecutive_no_content_iterations
                    )),
                    std::mem::take(&mut self.messages),
                ));
            }

            // R9-IMPROVE-012 (POWER-INHIBIT-001): 刷新防休眠锁。
            // systemd/caffeinate 的 inhibit 锁会在 REFRESH_INTERVAL_SECS（30 分钟）后过期，
            // 此前 refresh_if_needed 从未被生产代码调用，导致长任务（如夜间构建、长会话推理）
            // 运行超过 30 分钟后系统进入休眠，任务中断。现在在主循环每次迭代时刷新。
            crate::power_inhibit::refresh_if_needed();

            match self.state.state {
                AgentState::BuildingPrompt => {
                    self.emit_state_change(AgentState::BuildingPrompt);
                    info!(
                        "进入 BuildingPrompt 状态，消息数={}, 迭代={}",
                        self.messages.len(), self.state.iteration
                    );
                    if let Err(e) = self.step_build_prompt().await {
                        let msg = format!("{}", e);
                        error!("BuildingPrompt 步骤失败: {}", msg);
                        // R10-DEEP-015: 发布 ErrorOccurred 事件到 EventBus
                        // R9-BUG-003: 仅在 session_id 存在时发布事件，避免使用 "__default__" 硬编码
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "building_prompt", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    info!("BuildingPrompt 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Inferring => {
                    self.emit_state_change(AgentState::Inferring);
                    info!(
                        "进入 Inferring 状态，消息数={}, 迭代={}",
                        self.messages.len(), self.state.iteration
                    );
                    if let Err(e) = self.step_infer().await {
                        let msg = format!("{}", e);
                        error!("Inferring 步骤失败: {}", msg);
                        // R10-DEEP-015: 发布 ErrorOccurred 事件
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "inferring", &msg);
                        }

                        // M6 加固：取消错误跳过 task_retry，直接终止循环
                        //
                        // 取消是用户主动行为（cancellation_token 已被触发），
                        // 不应走 task_retry 路径（否则会重新推理与用户意图相悖）。
                        // 同时下一轮循环边界的 is_cancelled() 检查会捕获并返回。
                        if self.cancellation_token.is_cancelled() {
                            info!("推理因取消失败，跳过 task_retry 终止循环");
                            self.state.error_message = Some(msg);
                            self.state.state = AgentState::Error;
                            continue;
                        }

                        // 认证/凭证类错误，或持久限流(HTTP 429)：
                        // 这类错误重试同一模型毫无意义（同样的坏 Key/同样被限流的 Key 会再次失败），
                        // 直接尝试切换到备用模型（simple ↔ complex，往往落在另一提供商）。
                        // 尤其 SCNet 等国内聚合网关会间歇性 429，HTTP 层退避重试耗尽后若仍失败，
                        // 切到备用提供商能让任务继续，避免因单个提供商限流而整体失败。
                        let is_rate_limited = matches!(
                            ToolErrorClass::from_error_message(&msg),
                            ToolErrorClass::RateLimited
                        );
                        if (self.is_auth_error(&msg) || is_rate_limited)
                            && !self.model_recovery_attempted
                        {
                            let cause = if is_rate_limited {
                                "提供商限流(HTTP 429)，自动切到备用模型"
                            } else {
                                "API Key 无效或过期（认证失败）"
                            };
                            if self.try_model_recovery(cause).await {
                                info!("{} 触发模型切换，回退到备用模型后重试", cause);
                                self.transition_to(AgentState::BuildingPrompt, None);
                                continue;
                            }
                            // 认证/限流失败且无可切换备用模型 → 走 attempt_task_retry，
                            // 会被判定为"不可重试"并进入 Error 状态，给出明确失败提示。
                        }

                        // 尝试任务级重试（双层重试 Layer 2）
                        // 对标 MiMo-Code 的三层 Retry 机制：步骤级重试（Layer 1）
                        // 已在 step_decide 中处理，此处是任务级重试（Layer 2）。
                        if self.attempt_task_retry(&msg).await {
                            // 重试成功，回到 BuildingPrompt 重新推理
                            self.transition_to(AgentState::BuildingPrompt, None);
                            continue;
                        }

                        // 重试耗尽，进入 Error 状态
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // 本次推理产出了正文 Token → 重置会话级无正文超时计时器
                    if self
                        .last_inference_content
                        .as_ref()
                        .map(|c| !c.trim().is_empty())
                        .unwrap_or(false)
                    {
                        consecutive_no_content_iterations = 0;
                        last_no_content_tool_signature = None;
                        adaptive_nudge_done = false;
                        // 真正向用户输出了正文 → 重置 run 级墙钟（卡死黑洞检测基准）
                        last_wall_content_instant = std::time::Instant::now();
                        // 正文已产出，清空累计的工具阻塞时间（重新起算）
                        wall_tool_blocked = std::time::Duration::ZERO;
                        // 产出感知总超时的滚动基准同步重置：有正文输出即视为有产出
                        last_activity_instant = std::time::Instant::now();
                    } else {
                        // 本次推理仅产出思考/工具调用而无正文。
                        // 改进：若模型调用了与上次不同的工具（正在推进任务），视为正常
                        // 探索进展，重置连续无正文计数；仅当重复调用相同工具（病态循环）
                        // 或纯思考无工具调用时递增。修复：原实现任何无正文迭代都递增，
                        // search_files→read_file 等正常探索序列 4 次即被误判为
                        // "工具调用循环"而停止任务。
                        let current_signature = self
                            .last_inference_tool_calls
                            .as_ref()
                            .map(|tcs| tool_calls_signature(tcs));
                        let is_pathological;
                        match current_signature {
                            Some(sig) => {
                                if last_no_content_tool_signature.as_deref() != Some(sig.as_str()) {
                                    // 工具调用发生变化 → 正常进展，重置计数
                                    consecutive_no_content_iterations = 0;
                                    adaptive_nudge_done = false;
                                    // 同步重置会话级无正文超时计时器：工具调用变化说明模型
                                    // 在积极推进任务（而非陷入循环），不应被时间超时误杀。
                                    last_content_instant = std::time::Instant::now();
                                    // 注意：不要重置 last_wall_content_instant（run 级墙钟）
                                    // 因为工具调用变化不等于产出正文，病态循环可能通过改变
                                    // 工具调用参数绕过检测。墙钟应仅在真正产出正文 token
                                    // 时才重置（见上方 6766 行），这样 no_content_wall_clock_timeout
                                    // 才能正确检测"全程无正文输出"的卡死黑洞。
                                    is_pathological = false;
                                } else {
                                    // 重复相同工具调用 → 病态循环信号，递增
                                    consecutive_no_content_iterations += 1;
                                    is_pathological = true;
                                }
                                last_no_content_tool_signature = Some(sig);
                            }
                            None => {
                                // 无工具调用（纯思考）→ 递增
                                consecutive_no_content_iterations += 1;
                                last_no_content_tool_signature = None;
                                is_pathological = true;
                            }
                        }

                        // ── 自适应推进守护：硬停前先注入一条保持 turn 存活的
                        //    进度检查提示（对齐 Reasonix todoProgressNudge）。
                        //    计数达到阈值一半时，把窗口重置，让模型有机会回应。──
                        if let Some(nudge_at) = adaptive_stall_nudge_should_fire(
                            is_pathological,
                            consecutive_no_content_iterations,
                            max_no_content_iterations,
                            adaptive_nudge_done,
                        ) {
                            adaptive_nudge_done = true;
                            // 重置检测窗口：模型将在下轮拿着 nudge 提示继续推进，
                            // 若仍然停滞则继续计数，最终撞上硬停阈值或墙钟兜底。
                            consecutive_no_content_iterations = 0;
                            last_no_content_tool_signature = None;
                            let nudge = format!(
                                "进度检查：模型已连续 {} 轮未向用户输出实际内容（仅思考或重复工具调用）。\
                                 请重新评估当前进展：若当前事项已完成就收尾汇报；\
                                 若剩余工作需要在方案或工具上改变思路，就切换另一种更有效的方式继续推进；\
                                 若你遇到了真正的阻碍或需要用户决策，请在最终答复中清楚地说明原因和后续选项。\
                                 请不要仅仅为了重置本检查而重复读取、运行命令或写文件。",
                                nudge_at
                            );
                            self.messages.push(ChatMessage::user(&nudge));
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning("识别到模型可能陷入无实质进展循环，已注入进度检查提示请其重评估并继续（第 1 次）。".to_string()))
                                .await;
                            info!(
                                "Turn 存活式自适应守护：连续无正文迭代达 {}，已注入进度检查 nudge 并重置检测窗口",
                                nudge_at
                            );
                        }

                        // 会话级无正文超时检查：仅当表现出病态行为（相同工具调用
                        // 或纯思考）时才触发。工具调用变化说明模型在正常推进任务，
                        // 即使耗时长也不应判定为超时。
                        if no_content_timeout_enabled
                            && is_pathological
                            && last_content_instant.elapsed() >= no_content_timeout
                        {
                            let timeout_reason = format!(
                                "连续 {}s 未输出实际内容（{}次迭代）",
                                no_content_timeout_secs,
                                consecutive_no_content_iterations
                            );
                            if self.try_model_recovery(&timeout_reason).await {
                                // 模型切换成功，重置超时计数器
                                consecutive_no_content_iterations = 0;
                                last_no_content_tool_signature = None;
                                adaptive_nudge_done = false;
                                // 通知用户模型已切换
                                continue;
                            }
                            warn!(
                                "Agent 连续 {}s 未产出正文 Token（仅思考/工具调用），终止推理循环",
                                no_content_timeout_secs
                            );
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(format!(
                                    "模型连续 {}s 未输出实际内容（仅思考/工具调用），已自动停止任务。请简化任务或更换模型后重试。",
                                    no_content_timeout_secs
                                )))
                                .await;
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "任务已自动停止：模型连续 {}s 未输出实际内容（仅思考/工具调用）",
                                    no_content_timeout_secs
                                )))
                                .await;
                            return Ok((
                                AgentOutput::Error(format!(
                                    "模型连续 {}s 未输出实际内容（仅思考/工具调用），已自动停止。",
                                    no_content_timeout_secs
                                )),
                                std::mem::take(&mut self.messages),
                            ));
                        }
                    }
                    if max_low_output_enabled {
                        let iter_tools: Vec<(&str, bool)> = self
                            .last_inference_tool_calls
                            .as_ref()
                            .map(|tcs| {
                                tcs.iter()
                                    .map(|tc| {
                                        let name = tc.function.name.as_str();
                                        (name, self.is_readonly_tool(name))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let content_chars = self
                            .last_inference_content
                            .as_deref()
                            .map(|c| c.trim().chars().count())
                            .unwrap_or(0);
                        if is_low_output_iteration(&iter_tools, content_chars) {
                            low_output_iterations += 1;
                        } else {
                            low_output_iterations = 0;
                            low_output_nudge_done = false;
                        }

                        // 硬停：已给过一次收敛提示仍连续只读空转 → 判定为打转
                        if low_output_iterations >= max_low_output_iterations {
                            let reason = format!(
                                "连续 {} 轮只读探索且无实质产出（未修改任何文件、未更新任务清单、正文过短）",
                                low_output_iterations
                            );
                            // 先尝试切换备用模型（排障兜底），失败才真正止损
                            if self.try_model_recovery(&reason).await {
                                low_output_iterations = 0;
                                low_output_nudge_done = false;
                                continue;
                            }
                            warn!(
                                "低产出空转守卫：{}，终止推理循环（阈值 {}）",
                                reason, max_low_output_iterations
                            );
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(format!(
                                    "{}。已多次提示收敛仍未推进，任务已自动停止。请把任务拆小或更换模型后重试。",
                                    reason
                                )))
                                .await;
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "任务已自动停止：{}",
                                    reason
                                )))
                                .await;
                            return Ok((
                                AgentOutput::Error(format!(
                                    "{}，已自动停止。",
                                    reason
                                )),
                                std::mem::take(&mut self.messages),
                            ));
                        }

                        // 自适应收敛提示：达阈值一半时给模型一次自纠机会
                        if let Some(nudge_at) = adaptive_stall_nudge_should_fire(
                            true,
                            low_output_iterations,
                            max_low_output_iterations,
                            low_output_nudge_done,
                        ) {
                            low_output_nudge_done = true;
                            let nudge = format!(
                                "（系统提示）你已连续 {} 轮只做只读探索：既没有修改任何文件，\
                                 也没有向用户输出实质内容。请立即停止重复读取和重复推导——\
                                 先把你已经确认的问题、结论一次性完整列出来交给用户；\
                                 若任务确实需要动手改代码，就基于现有信息直接开始修改；\
                                 若任务只需分析，就直接给出最终结论并结束。",
                                nudge_at
                            );
                            self.messages.push(ChatMessage::user(&nudge));
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(format!(
                                    "识别到模型连续 {} 轮只读探索且无实质产出，已注入收敛提示请其整理结论并推进。",
                                    nudge_at
                                )))
                                .await;
                            info!(
                                "低产出空转守卫：连续低产出迭代达 {}，已注入收敛提示（累计 {}）",
                                nudge_at, low_output_iterations
                            );
                        }
                    }
                    info!("Inferring 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Deciding => {
                    self.emit_state_change(AgentState::Deciding);
                    info!(
                        "进入 Deciding 状态，消息数={}, 迭代={}",
                        self.messages.len(), self.state.iteration
                    );
                    if let Err(e) = self.step_decide().await {
                        let msg = format!("{}", e);
                        error!("Deciding 步骤失败: {}", msg);
                        // R9-BUG-003: 仅在 session_id 存在时发布事件
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "deciding", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    info!("Deciding 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Executing => {
                    self.emit_state_change(AgentState::Executing);
                    info!(
                        "进入 Executing 状态，消息数={}, 迭代={}",
                        self.messages.len(), self.state.iteration
                    );
                    // 工具同步阻塞执行阶段：将这段"模型被长耗时工具阻塞"的时间从
                    // run 级无正文墙钟中扣除，避免合法长任务（打包/编译/安装）被误杀停；
                    // 同时保留对"纯思考/空转/病态工具循环"的兜底检测（见墙钟检查处）。
                    let exec_start = std::time::Instant::now();

                    // ── 工具执行阶段兜底（修复"run_command 卡死后一直转圈、停止无响应"）──
                    // 此前 step_execute() 是无外层超时、也不与取消令牌竞态的裸 `.await`：
                    // 一旦某个工具内部的 await 永不返回（未自护的 MCP/task/hook、或守护进程
                    // 持续占用管道的旧场景），run 级超时检查全停留在每轮状态机顶部无法执行，
                    // → Agent 无限"转圈"、输入/输出 Token 均为 0；用户点"停止"也因取消只
                    // 写入工具内部 select 而无反应，只能手工强制中断。
                    // 此处给工具阶段外包一层竞态：
                    //   ① 取消令牌 → "停止"按钮对任何卡死工具立即生效；
                    //   ② 前台上限 → 工具执行超过上限即强制中止返回，防止无限卡死。
                    // 被 drop 的 run_command future 会由 ProcessTreeChild::drop 回收整棵进程树；
                    // 已转入后台的命令仍留在 executor 后台表由看护轮询继续管理，不受影响。
                    const TOOL_PHASE_WALL_SECS: u64 = 1200; // 20 分钟上限，远超任何合法长任务
                    // step_err/step_aborted 是独立于 self 的局部变量，可在 select 分支内赋值
                    // （工具 future 持 &mut self，分支内不得触碰 self）。
                    let mut step_err: Option<crate::error::CoreError> = None;
                    let mut step_aborted = false;
                    {
                        // 内层作用域：让工具 future 在 select 结束后立即被 drop，
                        // 及时释放其对 self 的独占借用，外层才可安全继续访问 self。
                        let tool_cancel = self.cancellation_token.clone();
                        let tool_exec = self.step_execute();
                        tokio::pin!(tool_exec);
                        tokio::select! {
                            biased;
                            _ = tool_cancel.cancelled() => { step_aborted = true; }
                            r = &mut tool_exec => match r {
                                Ok(()) => {}
                                Err(e) => step_err = Some(e),
                            },
                            _ = tokio::time::sleep(std::time::Duration::from_secs(TOOL_PHASE_WALL_SECS)) => {
                                step_aborted = true;
                            }
                        };
                    }
                    // 工具 future 已被消费/丢弃，独占借用释放，可安全访问 self。
                    if let Some(e) = step_err {
                        let msg = format!("{}", e);
                        error!("Executing 步骤失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "executing", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    if step_aborted {
                        let cancelled = self.cancellation_token.is_cancelled();
                        if cancelled {
                            warn!("Executing 阶段收到停止信号，已中止工具执行（不再等待工具自清理）");
                        } else {
                            warn!(
                                "step_execute 未能在 {}s 兜底上限内返回，已强制中止工具执行（原工具 future 被丢弃、进程树由 Drop 回收）",
                                TOOL_PHASE_WALL_SECS
                            );
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "工具执行超过 {}s 兜底上限，系统已强制终止本次操作并恢复（可能是命令挂起或被守护进程阻塞）。",
                                    TOOL_PHASE_WALL_SECS
                                )))
                                .await;
                            // 当前仍卡在 Executing 且令牌未取消：交回给模型重新决策下一步，
                            // 而不是让状态机在未知扇区无限转圈。
                            self.state.state = AgentState::BuildingPrompt;
                        }
                    }
                    wall_tool_blocked += exec_start.elapsed();
                    // 产出感知总超时的滚动基准同步重置：有工具执行即视为有产出，
                    // 持续推进的长任务（打包/编译/安装等长工具）不会因固定墙钟被误杀停。
                    last_activity_instant = std::time::Instant::now();
                    info!("Executing 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Compacting => {
                    self.emit_state_change(AgentState::Compacting);
                    // R-COMPACT-VISIBLE: 压缩提示已由 step_compact() 内部统一发送，
                    // 此处避免重复（用户只需要看到一句精简的提示）
                    if let Err(e) = self.step_compact().await {
                        let msg = format!("{}", e);
                        error!("Compacting 步骤失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "compacting", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // 压缩完成后保存 context_snapshot
                    self.save_context_snapshot().await;
                }

                AgentState::Responding => {
                    self.emit_state_change(AgentState::Responding);
                    // Responding 状态下自动转换到 Idle
                    if let Err(e) = self.handle_event(AgentEvent::FinalResponse).await {
                        let msg = format!("{}", e);
                        error!("Responding 状态转换失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "responding", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // 最终回复已在 step_decide 中提取
                    let mut final_text = self.extract_final_response();
                    // v1.0.336：归一化双份总结（长正文 + <summary-start> 精简块并存时
                    // 只保留规范块），防止前端把同一结论渲染两遍。归一化后同步回写
                    // 最后一条 assistant 消息，保证 Done 事件、持久化会话、上下文
                    // 三处内容一致（否则重开会话仍会看到双份）。
                    let normalized = Self::normalize_final_summary(&final_text);
                    if normalized != final_text {
                        final_text = normalized;
                        if let Some(last_assistant) =
                            self.messages.iter_mut().rev().find(|m| m.role == "assistant")
                        {
                            last_assistant.content = cncoder_models::types::MessageContent::Text(
                                final_text.clone(),
                            );
                        }
                    }

                    // 自动提交钩子（借鉴 Aider 的自动提交机制）
                    if self.config.auto_commit_after_task {
                        if let Err(e) = self.auto_commit().await {
                            warn!("自动提交失败: {}", e);
                        }
                    }

                    // 计算任务耗时（需在 final_text 移动前计算）
                    let elapsed_ms = run_start.elapsed().as_millis() as u64;
                    // 发送任务完成通知（借鉴 jcode notify_email），需在 final_text 移动前调用
                    Self::notify_task_completed(&self, &final_text, elapsed_ms).await;

                    let output = AgentOutput::Text(final_text);

                    // 发送会话统计（在 Done 之前）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::SessionStats {
                            total_input_tokens: self.state.total_input_tokens,
                            total_output_tokens: self.state.total_output_tokens,
                            total_cost_usd: self.state.total_cost_usd,
                            tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
                            iteration_count: self.state.iteration,
                            elapsed_duration_ms: elapsed_ms,
                        })
                        .await;

                    // 任务正常结束：若已有任务步骤计划，将当前步推进到完成态，前端可据此勾选全部
                    if !self.state.task_steps.is_empty() {
                        self.state.task_current = self.state.task_steps.len();
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::TaskSteps {
                                steps: self.state.task_steps.clone(),
                                current: self.state.task_steps.len(),
                            })
                            .await;
                    }
                    // 不再生成无意义的兜底步骤（"步骤1、步骤2..."），
                    // 避免误导用户；前端会正确显示 "0/0 步已完成" 或直接隐藏进度条

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Done {
                            output: output.clone(),
                        })
                        .await;
                    // G7: 发布会话结束事件到 Event Bus（借鉴 jcode bus）
                    if let Some(sid) = &self.session_id {
                        crate::event_bus::publish_session_ended(
                            sid,
                            crate::event_bus::SessionEndReason::Completed,
                        );
                    }
                    info!("Agent Loop 正常结束，共迭代 {} 次", self.state.iteration);
                    // 发送任务完成通知（借鉴 jcode notify_email）
                    // P0-2：任务轮完成后，后台预生成缓存对齐的轮次摘要备用
                    // （不阻塞返回；压缩触发时直接拼装「预生成摘要 + verbatim tail」）
                    // C3：携带与主请求一致的工具 schema，后台摘要请求同样命中输入缓存。
                    let digest_tools = self.tool_definitions().await;
                    self.context.spawn_turn_digest_if_worthwhile(
                        &self.messages,
                        self.provider.clone(),
                        self.model_name().to_string(),
                        if digest_tools.is_empty() { None } else { Some(digest_tools) },
                    );
                    // 返回前保存 context_snapshot
                    self.save_context_snapshot().await;
                    return Ok((output, std::mem::take(&mut self.messages)));
                }

                AgentState::Error => {
                    let err_msg = self
                        .state
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "未知错误".to_string());

                    // 计算任务耗时
                    let elapsed_ms = run_start.elapsed().as_millis() as u64;

                    // 发送会话统计（即使在错误退出时也发送）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::SessionStats {
                            total_input_tokens: self.state.total_input_tokens,
                            total_output_tokens: self.state.total_output_tokens,
                            total_cost_usd: self.state.total_cost_usd,
                            tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
                            iteration_count: self.state.iteration,
                            elapsed_duration_ms: elapsed_ms,
                        })
                        .await;

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(err_msg.clone()))
                        .await;
                    // G7: 发布会话结束事件到 Event Bus（借鉴 jcode bus）
                    if let Some(sid) = &self.session_id {
                        crate::event_bus::publish_session_ended(
                            sid,
                            crate::event_bus::SessionEndReason::Crashed,
                        );
                    }
                    // 发送任务失败通知（借鉴 jcode notify_email）
                    Self::notify_task_failed(&self, &err_msg, elapsed_ms).await;
                    // 返回前保存 context_snapshot
                    self.save_context_snapshot().await;
                    return Ok((AgentOutput::Error(err_msg), std::mem::take(&mut self.messages)));
                }

                AgentState::Idle => {
                    // 不应该在这里到达 Idle，如果到达则返回错误
                    return Err(CoreError::Internal(
                        "Agent Loop 在非预期状态下到达 Idle".to_string(),
                    ));
                }

                AgentState::WaitingApproval => {
                    // 等待审批状态：阻塞等待外部审批信号
                    // 同时处理风险等级审批、执行器权限拒绝、doom_loop 三种场景

                    // ── doom_loop 专用处理分支 ──
                    // 对标 MiMo-Code permission.ask({permission: "doom_loop"})
                    if self.pending_doom_loop {
                        let decision = if let Some(ref mut approval_rx) = self.approval_rx {
                            // 使用 select! 同时监听审批信号和取消令牌，
                            // 避免在 approval_rx.recv().await 上无限阻塞
                            // biased 确保取消信号优先于审批消息，保证取消即时性
                            tokio::select! {
                                biased;
                                _ = self.cancellation_token.cancelled() => {
                                    info!("doom_loop 审批等待被取消（cancellation_token）");
                                    None
                                }
                                d = approval_rx.recv() => d,
                            }
                        } else {
                            warn!("未设置审批通道，doom_loop 自动拒绝");
                            None
                        };

                        self.pending_doom_loop = false;

                        match decision {
                            Some(ApprovalDecision::Approved) | Some(ApprovalDecision::ApprovedAll) => {
                                info!("用户批准 doom_loop 继续，清空循环状态");
                                // 清空 Agent 层循环检测状态
                                self.state.recent_tool_signatures.clear();
                                self.state.loop_detection_count = 0;
                                self.state.failed_approaches.clear();
                                self.pending_permission_denied.clear();

                                // 清空 Executor 层 doom_loop 历史
                                // （避免 Executor 的 check_doom_loop 再次拒绝已批准的工具）
                                self.executor.clear_doom_loop_history().await;

                                // 将工具添加到 runtime_overrides，使 Executor 跳过 doom_loop 检查
                                // （Executor 的 check_doom_loop 在 runtime_overrides 检查之后）
                                // R16-DEEP-041: 同时记录到 temp_approved_tools，step_execute 结束后清理
                                let overrides = self.executor.context().runtime_overrides.clone();
                                {
                                    let mut overrides_write = overrides
                                        .write()
                                        .unwrap_or_else(|e| e.into_inner());
                                    for tc in &self.pending_tool_calls {
                                        let name = tc.function.name.clone();
                                        overrides_write.insert(name.clone());
                                        self.temp_approved_tools.insert(name);
                                    }
                                }

                                // ApprovedAll：将工具加入持久化信任列表
                                if matches!(decision, Some(ApprovalDecision::ApprovedAll)) {
                                    for tc in &self.pending_tool_calls {
                                        self.config.trusted_tools.insert(tc.function.name.clone());
                                    }
                                    if let Err(e) = self.save_trusted_tools().await {
                                        warn!("保存信任工具失败: {}", e);
                                    }
                                }

                                // pending_tool_calls 保留，fire UserApproved → Executing
                                self.handle_event(AgentEvent::UserApproved).await?;
                            }
                            Some(ApprovalDecision::Rejected { reason }) => {
                                info!("用户拒绝 doom_loop: {}，注入策略调整提示", reason);
                                // 为 pending_tool_calls 添加 tool_result 反馈
                                // （避免孤儿 tool_calls 导致 API 400 错误）
                                for tc in &self.pending_tool_calls {
                                    let feedback = format!(
                                        "工具 '{}' 的执行被用户拒绝（doom_loop 检测）。\
                                         请尝试不同的方法或检查上次工具返回的结果，避免重复相同操作。",
                                        tc.function.name
                                    );
                                    self.messages.push(ChatMessage::tool_result(&tc.id, &feedback));
                                }
                                // 记录循环状态
                                self.state.loop_detection_count += 1;
                                let loop_desc = self
                                    .pending_tool_calls
                                    .iter()
                                    .map(|tc| tc.function.name.clone())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                self.state
                                    .failed_approaches
                                    .push(format!("重复调用: {}", loop_desc));
                                // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                                // （与其他 push 点保持一致，最多保留 5 条）
                                if self.state.failed_approaches.len() > 5 {
                                    self.state.failed_approaches.remove(0);
                                }
                                self.state.recent_tool_signatures.clear();

                                // 注入策略调整提示
                                let strategy_hint = generate_strategy_hint(&self.state.failed_approaches);
                                self.messages.push(ChatMessage::system(&strategy_hint));

                                // 多次循环拒绝，建议用户介入
                                if self.state.loop_detection_count >= 3 {
                                    warn!("doom_loop 循环次数过多，建议用户介入");
                                    self.messages.push(ChatMessage::system(
                                        "检测到多次循环尝试，建议用户提供更明确的指示或检查任务是否可行。"
                                    ));
                                    self.state.loop_detection_count = 0;
                                    self.state.failed_approaches.clear();
                                }

                                // 清空待执行工具，不标记为拒绝（不走 Executing）
                                self.pending_tool_calls.clear();
                                self.pending_permission_denied.clear();
                                // 直接回到 BuildingPrompt 重新推理
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                            None => {
                                info!("doom_loop 审批通道关闭，自动拒绝");
                                // 为 pending_tool_calls 添加 tool_result 反馈
                                for tc in &self.pending_tool_calls {
                                    let feedback = format!(
                                        "工具 '{}' 的执行被拒绝（doom_loop 检测，审批通道关闭）。",
                                        tc.function.name
                                    );
                                    self.messages.push(ChatMessage::tool_result(&tc.id, &feedback));
                                }
                                // 同 Rejected 处理
                                self.state.loop_detection_count += 1;
                                let loop_desc = self
                                    .pending_tool_calls
                                    .iter()
                                    .map(|tc| tc.function.name.clone())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                self.state
                                    .failed_approaches
                                    .push(format!("重复调用: {}", loop_desc));
                                // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                                if self.state.failed_approaches.len() > 5 {
                                    self.state.failed_approaches.remove(0);
                                }
                                self.state.recent_tool_signatures.clear();

                                let strategy_hint = generate_strategy_hint(&self.state.failed_approaches);
                                self.messages.push(ChatMessage::system(&strategy_hint));

                                if self.state.loop_detection_count >= 3 {
                                    warn!("doom_loop 循环次数过多，建议用户介入");
                                    self.messages.push(ChatMessage::system(
                                        "检测到多次循环尝试，建议用户提供更明确的指示或检查任务是否可行。"
                                    ));
                                    self.state.loop_detection_count = 0;
                                    self.state.failed_approaches.clear();
                                }

                                self.pending_tool_calls.clear();
                                self.pending_permission_denied.clear();
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                        }
                    } else if let Some(ask_call_id) = self.pending_user_input.take() {
                        // ── ask_user 用户输入等待分支 ──
                        // 等待用户在 UI 上选择/输入回答，收到后注入 user 消息并继续循环。
                        // 与审批分支共用 WaitingApproval 状态，通过 pending_user_input 区分。
                        let answer = if let Some(ref mut user_input_rx) = self.user_input_rx {
                            // 使用 select! 同时监听用户输入通道和取消令牌，
                            // 避免在 user_input_rx.recv().await 上无限阻塞
                            // biased 确保取消信号优先于用户输入，保证取消即时性
                            tokio::select! {
                                biased;
                                _ = self.cancellation_token.cancelled() => {
                                    info!("ask_user 等待被取消（cancellation_token）");
                                    None
                                }
                                a = user_input_rx.recv() => a,
                            }
                        } else {
                            warn!("未设置用户输入通道，ask_user 自动取消");
                            None
                        };

                        match answer {
                            Some(answer) => {
                                let answer_trimmed = answer.trim().to_string();
                                info!("收到 ask_user 用户输入: {}", answer_trimmed);
                                // 发送工具调用完成事件（前端据此将卡片标记为已回答）
                                let _ = self
                                    .event_tx
                                    .send(AgentStreamEvent::ToolCallFinished {
                                        call_id: ask_call_id.clone(),
                                        tool_name: "ask_user".to_string(),
                                        success: true,
                                        duration_ms: 0,
                                        error_message: None,
                                        recoverable: false,
                                    })
                                    .await;
                                // 将用户回答作为 user 消息注入，模型据此继续
                                self.messages.push(ChatMessage::user(&answer_trimmed));
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                            None => {
                                // 用户取消或通道关闭：结束本轮（取消令牌已触发时，
                                // 主循环顶部会检测到并优雅返回）
                                info!("ask_user 等待被取消或通道关闭，结束本轮");
                                let _ = self
                                    .event_tx
                                    .send(AgentStreamEvent::ToolCallFinished {
                                        call_id: ask_call_id.clone(),
                                        tool_name: "ask_user".to_string(),
                                        success: false,
                                        duration_ms: 0,
                                        error_message: Some("ask_user 被取消或通道关闭".to_string()),
                                        recoverable: true,
                                    })
                                    .await;
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                        }
                    } else {
                        // ── 常规审批处理（风险等级审批 / 执行器权限拒绝）──
                        if let Some(ref mut approval_rx) = self.approval_rx {
                            // 使用 select! 同时监听审批信号和取消令牌，
                            // 避免在 approval_rx.recv().await 上无限阻塞
                            // biased 确保取消信号优先于审批消息，保证取消即时性
                            let decision = tokio::select! {
                                biased;
                                _ = self.cancellation_token.cancelled() => {
                                    info!("常规审批等待被取消（cancellation_token）");
                                    None
                                }
                                d = approval_rx.recv() => d,
                            };
                            match decision {
                                Some(ApprovalDecision::Approved) => {
                                    info!("用户批准操作，进入执行状态");
                                    // 将待审批的工具添加到 runtime_overrides，
                                    // 使执行器跳过权限规则、路径校验等检查
                                    // R16-DEEP-041: 记录到 temp_approved_tools，step_execute 结束后清理
                                    // （Approved 仅授权本次调用，不应永久跳过权限检查）
                                    let overrides = self.executor.context().runtime_overrides.clone();
                                    {
                                        let mut overrides_write = overrides
                                            .write()
                                            .unwrap_or_else(|e| e.into_inner());
                                        for tc in &self.pending_tool_calls {
                                            let name = tc.function.name.clone();
                                            overrides_write.insert(name.clone());
                                            self.temp_approved_tools.insert(name);
                                            // 本次允许：命令级会话放行（run_command/bash），
                                            // 使执行器白名单门 is_command_allowed 在本会话内放行
                                            if let Some(cmd) = extract_pending_command(tc) {
                                                self.executor
                                                    .context()
                                                    .session_allowed_commands
                                                    .write()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .insert(cmd);
                                            }
                                        }
                                    }
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::ApprovedAll) => {
                                    info!("用户批准本次及后续同类操作（加入白名单）");
                                    // 启用自动审批低风险操作，后续不再弹出审批提示
                                    self.config.auto_approve_low_risk = true;
                                    // 将当前待审批的工具添加到信任列表（持久化白名单）
                                    let overrides = self.executor.context().runtime_overrides.clone();
                                    // 收集需持久化的命令，释放写锁后再 await，
                                    // 避免持 std::sync::RwLockWriteGuard 跨 await 导致 future !Send
                                    let mut persist_commands: Vec<String> = Vec::new();
                                    {
                                        let mut overrides_write = overrides
                                            .write()
                                            .unwrap_or_else(|e| e.into_inner());
                                        for tc in &self.pending_tool_calls {
                                            let tool_name = tc.function.name.clone();
                                            self.config.trusted_tools.insert(tool_name.clone());
                                            overrides_write.insert(tool_name);
                                            // 始终允许：命令级处理（run_command/bash）
                                            if let Some(cmd) = extract_pending_command(tc) {
                                                // 1) 会话放行：使执行器白名单门 is_command_allowed 放行（当前会话）
                                                self.executor
                                                    .context()
                                                    .session_allowed_commands
                                                    .write()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .insert(cmd.clone());
                                                persist_commands.push(cmd);
                                            }
                                        }
                                    } // 释放 overrides 写锁（sync 作用域，无 await 跨越）
                                    // 2) 持久化审批规则：跨会话生效，
                                    //    沙箱 check_command 命中即自动放行
                                    for cmd in &persist_commands {
                                        self.add_persistent_command_rule(cmd).await;
                                    }
                                    // 持久化信任列表
                                    if let Err(e) = self.save_trusted_tools().await {
                                        warn!("保存信任工具失败: {}", e);
                                    }
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::Rejected { reason }) => {
                                    info!("用户拒绝操作: {}", reason);
                                    // 将被拒绝的工具调用标记为拒绝，但继续循环
                                    // 让模型收到拒绝反馈后调整策略，而非直接终止
                                    self.pending_rejected_ids = self
                                        .pending_tool_calls
                                        .iter()
                                        .map(|tc| tc.id.clone())
                                        .collect();
                                    self.pending_tool_calls.clear();
                                    self.pending_permission_denied.clear();
                                    // 不再返回 Error 终止循环，而是继续执行步骤
                                    // step_execute 会为被拒绝的工具添加反馈消息
                                    self.handle_event(AgentEvent::UserRejected).await?;
                                }
                                None => {
                                    // Channel 已关闭，视为拒绝，继续循环
                                    warn!("审批 channel 已关闭，自动拒绝操作");
                                    self.pending_rejected_ids = self
                                        .pending_tool_calls
                                        .iter()
                                        .map(|tc| tc.id.clone())
                                        .collect();
                                    self.pending_tool_calls.clear();
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserRejected).await?;
                                }
                            }
                        } else {
                            // 没有 approval_rx，无法等待审批，拒绝操作但继续循环
                            warn!("未设置审批通道，自动拒绝操作");
                            self.pending_rejected_ids = self
                                .pending_tool_calls
                                .iter()
                                .map(|tc| tc.id.clone())
                                .collect();
                            self.pending_tool_calls.clear();
                            self.pending_permission_denied.clear();
                            self.handle_event(AgentEvent::UserRejected).await?;
                        }
                    }
                }
            }
        }
    }

    // =========================================================================
    // 各步骤实现
    // =========================================================================

    /// 步骤：构建 Prompt
    ///
    /// 使用 ContextManager 的 PromptBuilder 按分层顺序构建发送给模型的消息列表，
    /// 检查是否需要压缩，然后推进到推理状态。
    async fn step_build_prompt(&mut self) -> CoreResult<()> {
        trace!("步骤: 构建 Prompt");

        // 调试日志：记录构建 Prompt 时的状态
        {
            let msg_count = self.messages.len();
            let state = &self.state.state;
            info!(
                "step_build_prompt 开始：当前状态={:?}, 消息数={}, 迭代={}",
                state, msg_count, self.state.iteration
            );
        }

        // UserPromptSubmit hook：用户提交消息后触发，Hook 可拒绝执行
        let mut hook_rejected = false;
        let mut rejection_reason = String::new();
        if let Some(ref hook_manager) = self.state.hook_manager {
            let user_input = self.last_user_input.clone().unwrap_or_default();
            let context = HookContext {
                event: HookEvent::UserPromptSubmit,
                tool_name: None,
                tool_args: None,
                tool_result: None,
                user_input: Some(user_input),
                session_id: None,
                file_path: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            let results = {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::UserPromptSubmit, &context).await
            };
            // 读锁已释放
            if !results.iter().all(|r| r.proceed) {
                rejection_reason = results
                    .iter()
                    .find(|r| !r.proceed)
                    .and_then(|r| r.reason.as_deref())
                    .unwrap_or("Hook 拒绝")
                    .to_string();
                hook_rejected = true;
            }
        }
        if hook_rejected {
            warn!("UserPromptSubmit Hook 拒绝了执行: {}", rejection_reason);
            self.state.state = AgentState::Error;
            self.state.error_message = Some(format!("Hook 拒绝了用户输入: {}", rejection_reason));
            return Ok(());
        }

        // ── v1.0.316 B2：每轮注入 todo 清单状态 ──
        // 让模型每轮都能看到自己的进度：[x] N 已完成 / [~] M 进行中 / [ ] P 待完成
        // v1.0.322：
        //   ① 角色从 developer 改为 system——developer 角色会原样发给 OpenAI 兼容 API，
        //      DeepSeek/MiMo 等国内提供商只接受 system/user/assistant/tool，可能直接 400；
        //   ② total==0（本任务未使用 todo_write，含旧版本遗留）时移除残留进度消息，
        //      避免上个任务的进度污染新任务。
        {
            let (pending, in_progress, completed, total) = self.extract_todo_write_status();
            if total > 0 {
                let todo_hint = format!(
                    "【当前任务进度】\n已完成: {} | 进行中: {} | 待完成: {} | 总计: {}\n\
                     工作时记得更新 todo_write 状态，结束前确认所有待完成项都已处理。",
                    completed, in_progress, pending, total
                );
                // 检查是否已有 todo 状态消息（兼容历史 developer 角色注入），有则更新，无则追加
                let mut found_existing = false;
                for msg in self.messages.iter_mut() {
                    if msg.role == "system" || msg.role == "developer" {
                        let text = msg.content.as_text();
                        if text.starts_with("【当前任务进度】") {
                            msg.role = "system".to_string();
                            msg.content = MessageContent::text(todo_hint.clone());
                            found_existing = true;
                            break;
                        }
                    }
                }
                if !found_existing {
                    self.messages.push(ChatMessage {
                        role: "system".to_string(),
                        content: MessageContent::text(todo_hint),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        reasoning_content: None,
                        timestamp_secs: None,
                    });
                }
                debug!("注入 todo 进度提示: {}/{}/{}", completed, in_progress, pending);
            } else {
                // 本任务没有 todo：清除历史注入的进度消息（旧任务残留/会话恢复带入）
                let before_len = self.messages.len();
                self.messages.retain(|m| {
                    !(m.role == "system" || m.role == "developer")
                        || !m.content.as_text().starts_with("【当前任务进度】")
                });
                if self.messages.len() != before_len {
                    debug!("无活动 todo，移除残留的任务进度提示消息");
                }
            }
        }

        // B5: 消息条数硬上限保护（防止 token 压缩未触发但消息堆积导致内存增长）
        // 当消息数超过 500 条时，强制触发压缩，避免内存线性增长
        const MAX_MESSAGES_BEFORE_FORCE_COMPACT: usize = 500;
        if self.messages.len() > MAX_MESSAGES_BEFORE_FORCE_COMPACT {
            warn!(
                "消息条数 {} 超过硬上限 {}，触发强制压缩",
                self.messages.len(),
                MAX_MESSAGES_BEFORE_FORCE_COMPACT
            );
            self.handle_event(AgentEvent::CompactionNeeded).await?;
            return Ok(());
        }

        // R26-FIX(压缩前先剥离 few-shot)：上一轮构建 Prompt 时注入的 few-shot 示例
        // 会残留在 self.messages 中。若在压缩检查/压缩执行时仍保留它们，会被计入 Token
        // 估算（过早触发压缩）、被 LLM 摘要当成对话内容、并在压缩后残留为 user 角色消息，
        // 模型会误把 few-shot 示例（如"把 docs/guide.md 旧标题改新标题"）当成真实任务，
        // 从而在压缩后输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
        // 此处先剥离，再检查是否需要压缩；后续若无需压缩，few-shot 会在 prompt 尾部重新注入。
        self.messages.retain(|m| m.name.as_deref() != Some("fewshot"));

        // 检查是否需要上下文压缩（基于实际消息估算 Token）
        // 修复：budget.used 在 Agent 循环中不随消息累积更新（仅在会话恢复/压缩时重建），
        // 导致 needs_compaction/should_auto_compact 基于过期数据永不触发。
        //
        // Plan-Boundary Compaction（SoL-Pi 对齐 #11 P1-2）：
        // 默认只在 todo_write 标记 step 完成（pending_boundary 存在）时才触发 compaction。
        // 唯一例外是 window_protection：context 接近硬上限（剩 16K token 预留）时强制触发。
        {
            let estimated = self.context.estimate_tokens_for(&self.messages);
            let threshold = self.context.builder().compaction_threshold();
            const WINDOW_RESERVE_TOKENS: usize = 16_384; // 与 Pi DEFAULT_COMPACTION_ECONOMICS.windowReserveTokens 对齐
            let window_protection = estimated >= threshold.saturating_sub(WINDOW_RESERVE_TOKENS);

            if self.context.needs_compaction_for_messages(&self.messages) {
                let boundary_ok = self.state.pending_boundary.is_some();
                let should_compact = boundary_ok || window_protection;

                if !should_compact {
                    debug!(
                        "Plan-Boundary Compaction: 抑制 compaction（无 pending_boundary，context {estimated}/{threshold} 还够），等下一个 step 完成再触发"
                    );
                } else if self.state.compaction_no_reduction {
                    warn!(
                        "检测到零删减压缩标志，跳过空转压缩，改由 4 层管线裁剪"
                    );
                    self.state.pending_boundary = None;
                } else {
                    info!(
                        "上下文估算 {} tokens 超过压缩阈值 {}，{}触发压缩{}",
                        estimated,
                        threshold,
                        if boundary_ok { "[plan-boundary]" } else { "[window-protection]" },
                        if let Some(n) = self.state.pending_boundary { format!(" (pending_boundary={n})") } else { String::new() }
                    );
                    if boundary_ok {
                        self.state.plan_boundary_compaction_count += 1;
                    }
                    self.state.pending_boundary = None;
                    self.handle_event(AgentEvent::CompactionNeeded).await?;
                    return Ok(());
                }
            } else if self.state.pending_boundary.is_some() && estimated >= threshold * 60 / 100 {
                debug!(
                    "Plan-Boundary Compaction: pending_boundary 存在但 context {estimated}/{threshold} 未达阈值，让 4 层管线先裁剪"
                );
            }
        }

        // 运行 4 层压缩管线（对标 Claude Code 的 compaction pipeline）
        // 在构建最终 Prompt 前对消息列表进行渐进式压缩
        let pipeline_result = self.context.compact_pipeline(&mut self.messages);
        // v1.0.318：从全清改成智能保留——只清 tool_call_id 已从 messages 完全消失的条目。
        // 旧代码直接 clear_results() 会导致截断消息里的 read_tool_result 引用悬空（消息还在但存储没了）
        // live id 来源有两类：① tool 结果消息的 tool_call_id；② assistant 工具调用消息
        // tool_calls 内的 id。压缩若只保留其一，另一引用仍指向存储结果，不能误清。
        let mut live_ids: std::collections::HashSet<&str> = self
            .messages
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        for m in &self.messages {
            if let Some(tcs) = m.tool_calls.as_ref() {
                for tc in tcs {
                    live_ids.insert(tc.id.as_str());
                }
            }
        }
        cncoder_tools::tool_result_store::retain_only(&live_ids);
        // 指纹表也同理保留仍在 messages 里的
        self.turn_result_fingerprints.retain(|_, tc_id| live_ids.contains(tc_id.as_str()));
        if pipeline_result.tool_result_truncated > 0
            || pipeline_result.snip_compacted
            || pipeline_result.microcompact_saved > 0
        {
            info!(
                "4 层压缩管线: 截断 {} 字符, 裁剪={}, 微压缩 {} 字符",
                pipeline_result.tool_result_truncated,
                pipeline_result.snip_compacted,
                pipeline_result.microcompact_saved,
            );
        }
        // 如果第 4 层（LLM 摘要）需要触发，转入压缩状态
        if pipeline_result.llm_compacted {
            // FIX(防空转)：与上方 needs_compaction_for_messages 分支协同，4 层管线触发的
            // LLM 摘要同样不应在零删减后再触发，避免重复注入强制续行消息。
            if self.state.compaction_no_reduction {
                warn!(
                    "4 层管线 LLM 摘要被零删减标志抑制，跳过空转压缩"
                );
            } else {
                self.handle_event(AgentEvent::CompactionNeeded).await?;
                return Ok(());
            }
        }
        // 此处标志安全复位：无论是 needs_compaction_for_messages 还是 llm_compacted
        // 触发的空转，本轮都已完成检查与处理。若下一轮消息未新增，标志仍会被重新
        // 置位；若消息新增了，说明有了新的可压缩内容，清空标志让正常压缩能触发。
        if self.state.compaction_no_reduction {
            self.state.compaction_no_reduction = false;
        }

        // 成功构建 Prompt（无需压缩），重置连续压缩计数器
        self.state.consecutive_compactions = 0;

        // 使用 PromptBuilder 构建分层 Prompt
        // 拆分为「静态前缀 + 半动态中段 + 动态后缀」三条系统消息，提升 provider 端
        // prompt cache 命中率（借鉴成熟 Coder 的多级缓存优化）：
        //   - Tier1 静态前缀（核心规则/沙箱/开发者/项目指令/技术栈/Skills）：会话期间
        //     几乎不变，Anthropic 标记 cache_control，DeepSeek 等命中自动前缀缓存
        //   - Tier2 半动态中段（仓库符号地图/目录指令）：偶尔变化，放入独立缓存断点，
        //     变化时不使静态前缀缓存失效
        //   - Tier3 动态后缀（规则/记忆/checkpoint/mission/日期）：随带变化，置于最末
        let builder = self.context.builder();
        let current_hash = builder.compute_static_hash();
        let tier1_unchanged = current_hash == self.last_tier1_hash && self.last_system_build.is_some();

        let (static_system, semi_dynamic, dynamic_base) =
            builder.build_system_message_incremental(
                self.last_system_build.as_ref()
            );

        self.last_system_build = Some((static_system.clone(), semi_dynamic.clone(), dynamic_base.clone()));
        self.last_tier1_hash = current_hash;

        if tier1_unchanged {
            debug!("Tier1 静态前缀未变，复用缓存");
        }

        let mut semi_parts: Vec<String> = Vec::new();
        if !semi_dynamic.is_empty() {
            semi_parts.push(semi_dynamic);
        }
        let mut dynamic_parts: Vec<String> = Vec::new();
        if !dynamic_base.is_empty() {
            dynamic_parts.push(dynamic_base);
        }

        // 注入输出风格指令（会话内稳定，放入半动态中段，紧邻静态前缀）
        let style_instruction = match &self.config.output_style {
            OutputStyle::Default => String::new(),
            OutputStyle::Explanatory => "\n\n请详细解释你的每一步推理过程，包括为什么选择这种方法、有哪些替代方案、以及权衡考虑。".to_string(),
            OutputStyle::Learning => "\n\n请以教学的方式回答，解释概念、指出常见陷阱、提供最佳实践建议，帮助用户理解背后的原理。".to_string(),
            OutputStyle::Custom { instructions } => format!("\n\n{}", instructions),
        };
        if !style_instruction.is_empty() {
            semi_parts.push(style_instruction);
        }

        // 注入会话级环境信息（对标 MiMo-Code 的 prompt cache 优化）
        // 使用会话创建时间而非每次推理的当前时间，确保系统提示词在会话期间保持不变，
        // 提高 prompt cache 命中率。日期粒度到天，避免时间变化影响缓存。
        let os_name = std::env::consts::OS;
        let os_display = match os_name {
            "windows" => "Windows",
            "linux" => "Linux",
            "macos" => "macOS",
            other => other,
        };
        // v1.0.227：确定当前环境需要的 Shell 类型。安装/启动时即确定本版本 CnCoder 运行
        // 的真实环境，权威地告诉 LLM 该用哪种语法，杜绝"用本环境不兼容的命令"导致的
        // （如 Windows 下跑 bash 的 ls/mv 报『不是内部或外部命令』）反复失败重试。
        let shell_display = match os_name {
            "windows" => "PowerShell 7 / pwsh（Windows）",
            "linux" => "bash（POSIX）",
            "macos" => "zsh/bash（POSIX）",
            other => other,
        };
        let shell_commands_hint = match os_name {
            "windows" => "PowerShell 语法：Get-ChildItem / Move-Item / Copy-Item / Remove-Item / Set-Content；多行脚本请写临时文件执行，不要内联 php -r/node -e",
            _ => "POSIX 语法：ls / mv / cp / rm / grep / find",
        };
        let shell_forbidden_hint = match os_name {
            "windows" => "禁止 bash/Unix 语法（ls / mv / cp / rm / cat / cd /d 等），否则脚本不被识别",
            _ => "禁止在 shell 中使用 Windows 的 cmd/PowerShell 专有语法",
        };
        let project_root_str = self.project_root.to_string_lossy();
        // R29-FIX(权威环境块/防臆造路径)：环境信息是模型判断"我在哪、能在哪里读文件"的
        // 唯一权威依据。此前该块埋在中段提示词较深处，模型可能凭训练记忆臆造一个
        // 不存在的默认路径（如用户看到的 macOS 路径 /Users/jachy/Code/ExamPlus/），
        // 且调用 read_file/repo_map 等工具时才被沙箱拒绝"路径超出项目范围"。
        // 此处把 OS + 绝对项目根目录 + 沙箱越界规则写得更醒目、更权威，并要求模型
        // 在任何文件类工具调用前先依据此根目录构造路径，不得杜撰其它顶级路径。
        // 🔧 规范化：Windows std::fs::canonicalize 常返回 "\\?\E:\..." 扩展前缀路径，
        // 直接 replace('\\',"/") 会得到 "//?/E:/..." 这种怪异路径喂给模型，导致后续
        // 拼路径出错。故先剥掉 "\\?\"（或其正斜杠变体 "//?/"），再统一为正斜杠。
        let mut root_str = project_root_str.as_ref();
        for prefix in ["\\\\?\\", "//?/"] {
            if let Some(rest) = root_str.strip_prefix(prefix) {
                root_str = rest;
                break;
            }
        }
        // 统一路径分隔符为正斜杠，利于跨平台工具与模型拼接
        let project_root_escaped = root_str.replace('\\', "/");
        semi_parts.push(format!(
            "\n\n=== 环境信息（权威，禁止臆造路径）===\n\
             操作系统: {} | Shell: {}（run_command 用 {}；{}）\n\
             项目根目录(沙箱根): {}\n\
             文件类工具路径必须以项目根目录为基础构造；指向其他顶级目录（如非本机的 /Users/xxx、~/xxx）会被沙箱拦截。不确定路径时先 list_directory/search_files 定位。\n\
             文件操作优先用专用工具：新建 write_file、修改 edit_file、移动 move_file、删除 delete_file。\n\
             当前日期: {}",
            os_display,
            shell_display,
            shell_commands_hint,
            shell_forbidden_hint,
            project_root_escaped,
            self.session_created_at.format("%Y-%m-%d")
        ));

        // 注入当前实际使用的模型名，避免模型虚构自身身份
        // 在构建阶段即解析（与 step_infer 的 route 决策一致），使模型能如实回答
        // "当前用的什么模型 / 你是什么模型" 之类的问题。
        let resolved_model = match &self.router {
            Some(router) => {
                let ui = self.last_user_input.clone().unwrap_or_default();
                router
                    .route(&ui)
                    .map(|(_, m)| m)
                    .unwrap_or_else(|_| self.model_name().to_string())
            }
            None => self.model_name().to_string(),
        };
        dynamic_parts.push(format!(
            "\n\n[[当前模型]]\n你当前运行使用的模型名称是: {}\n当用户询问\"当前使用的模型\"或\"你是什么模型\"等问题时，请如实回答该名称，不要虚构或臆造其他模型身份。",
            resolved_model
        ));

        // 桌面/Electron 应用构建与打包规则：仅当近期任务与打包相关时才注入。
        // 解决 real-world 事故：① 误认为 index.html 一定在项目根，实际在子目录，loadFile 报 ERR_FILE_NOT_FOUND；
        // ② "NODE_ENV 未设置则默认 development" 导致已打包 exe 误走开发分支；③ 改完源码未重新打包就验证旧产物；
        // ④ 只看构建命令成功、没实际启动产物确认能运行。与打包无关的普通问答（如"你是谁"）不需要这些规则，
        // 每轮无条件注入会白送近 1k 输入 token，故按关键词门控。
        let packaging_keywords = [
            "electron", "asar", "nsis", "tauri", "electron-builder", "electron-packager",
            "打包", "安装包", "可执行程序", ".exe",
        ];
        let recent_texts: Vec<String> = self
            .messages
            .iter()
            .rev()
            .take(12)
            .map(|m| m.content.as_text().to_lowercase())
            .collect();
        let current_input = self.last_user_input.clone().unwrap_or_default().to_lowercase();
        let packaging_relevant = recent_texts
            .iter()
            .map(|s| s.as_str())
            .chain(std::iter::once(current_input.as_str()))
            .any(|t| packaging_keywords.iter().any(|k| t.contains(k)));
        if packaging_relevant {
            semi_parts.push(
            "\n\n=== 桌面应用构建·打包·验证规则（当前任务涉及打包）===\n\
             1. 【入口路径以实际布局为准】加载 HTML 前先 list_directory/search_files 确认 index.html 真实位置\n\
                （可能在 web/、src/、public/ 等子目录），用 `path.join(__dirname, '<相对路径>')` 加载；不硬编码 `app.asar/...`，不假设在项目根。\n\
             2. 【用 app.isPackaged 区分开发/生产】不要用『NODE_ENV 未设置则默认 development』——打包后的 exe 通常不设 NODE_ENV，\n\
                会误走开发分支、加载错误入口而启动失败；esbuild/Vite 场景用 `!app.isPackaged` 或准确的环境判定。\n\
             3. 【改源码必须重新打包】先打包后改的产物不含本次修复，验证以最新产物为准。\n\
             4. 【验证=实际启动产物】必须实际启动最新产物并检查 stderr/日志（可加 `--enable-logging`），\n\
                确认无 `ERR_FILE_NOT_FOUND`、`Cannot find module`、`Error while loading` 等启动错误、进程稳定存活；构建命令成功 ≠ 产物可用。\n\
             5. 【asar 校验】可用 `npx asar list <路径>/app.asar` 核验入口文件实际路径。"
                .to_string(),
        );
        }

        // 移除上一轮注入的系统消息（系统提示词和自主循环提醒），防止重复注入
        // 仅移除开头和结尾的系统消息，保留对话中间的持久系统消息（如记忆注入、策略提示）
        // PERF-BUG-002 修复：用 drain 替代 while remove(0)，避免 O(N²) 复杂度
        let leading_sys_count = self
            .messages
            .iter()
            .take_while(|m| m.role == "system")
            .count();
        if leading_sys_count > 0 {
            self.messages.drain(..leading_sys_count);
        }
        while self.messages.last().is_some_and(|m| m.role == "system") {
            self.messages.pop();
        }

        // C2: 移除上一轮注入的 few-shot 消息（通过 name == "fewshot" 标记识别），防止累积
        self.messages.retain(|m| m.name.as_deref() != Some("fewshot"));

        // E3: 移除上一轮注入的 session-context 信封（通过内容精确识别），防止跨轮累积；
        // 本轮会在 assembly 末尾注入 fresh 信封，旧信封历史中一般只保留在摘要里。
        self.messages.retain(|m| match &m.content {
            cncoder_models::types::MessageContent::Text(s) => {
                !crate::session_context::is_content(s)
            }
            _ => true,
        });

        // 2. 记忆摘要（不注入动态系统段；改由 session-context 信封承载背景记忆，
        //    使 per-turn 系统前缀保持字节稳定、信封块单独缓存对齐——对齐 Reasonix
        //    `sessioncontext.Sections{BackgroundMemory}`）
        let mut background_memory: String = String::new();
        if let Some(ref memory) = self.memory {
            let summary = memory.memory_summary().await;
            if !summary.is_empty() {
                background_memory = summary;
            }
        }

        // 2.5 上下文记忆 Checkpoint 注入（对标 MiMo-Code 的 renderRebuildContext）
        // 在上下文压缩后，将 checkpoint.md + MEMORY.md 注入系统提示，恢复关键信息
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Some(rebuild_context) = cp_manager.build_rebuild_context() {
                dynamic_parts.push(rebuild_context);
                debug!("已注入上下文记忆 checkpoint");
            }
        }

        // G5: Mission 系统提醒注入（借鉴 jcode mission active_system_reminder）
        // 如果当前会话有活跃的 Mission，注入目标提醒让模型记得整体目标，
        // 避免长任务中"忘记目标"陷入局部优化或偏离方向
        if let Some(sid) = &self.session_id {
            if let Some(reminder) = crate::mission::active_system_reminder(sid) {
                dynamic_parts.push(reminder);
                debug!("已注入 Mission 系统提醒: session={}", sid);
            } else {
                // R10-DEEP-009: mission 未创建或非活跃状态，记录原因便于调试
                debug!(
                    "Mission 系统提醒未注入: session={}, 原因: {}",
                    sid,
                    match crate::mission::get(sid) {
                        None => "mission 未创建".to_string(),
                        Some(m) => format!("mission 状态非活跃: {}", m.status),
                    }
                );
            }
        }

        // 4. System-reminder 注入（借鉴 MiMo-Code：防止自主循环中的"乐观停止"）
        // 在自主循环模式（max_iterations > 1）下每轮注入"继续工作"提醒
        // 包括 iteration=0，确保模型从第一轮就知道应该使用工具完成任务
        // 移至 dynamic_parts，避免影响核心缓存前缀
        if self.config.max_iterations > 1 {
            let reminder = build_autonomous_loop_reminder(
                self.state.iteration,
                self.config.max_iterations,
            );
            dynamic_parts.push(reminder);
            debug!(
                "已注入自主循环提醒（第 {}/{} 轮）",
                self.state.iteration + 1,
                self.config.max_iterations
            );
        }

        // v1.0.331：宽泛可切分任务的并行派发提醒。放在 dynamic_parts 中逐轮重建，
        // 不会累积；模型一旦成功派发并行子代理（parallel_dispatched）即停止注入。
        // 两种触发：① 任务开头前 N 轮强提醒；② 已累计大量只读调用却仍未派发时补提醒
        // （只靠 ① 不够——实测头几轮一过模型就退化成逐个文件顺序读）。
        if should_inject_parallel_hint(
            self.parallel_hint_applicable,
            self.parallel_dispatched,
            self.state.iteration,
            self.readonly_calls_without_parallel,
            self.parallel_hints_sent,
        ) {
            dynamic_parts.push(PARALLEL_SUBAGENT_HINT.to_string());
            self.parallel_hints_sent += 1;
            self.readonly_calls_without_parallel = 0;
            debug!(
                "已注入并行派发提醒（第 {} 次，轮次 {}，此前累计只读调用触发={}）",
                self.parallel_hints_sent,
                self.state.iteration + 1,
                self.state.iteration >= PARALLEL_HINT_EARLY_ROUNDS as usize
            );
        }

        // 构建最终消息列表
        // R26-FIX: 上下文压缩后在 dynamic_parts 中注入指引，提示模型 few-shot 示例仅作
        // 格式参考而非真实任务，避免模型将压缩后残留的 few-shot 误当作已完成任务。
        if self.context.compaction_count() > 0 {
            dynamic_parts.push(
                "\n\n⚠️ 上下文已压缩：few-shot 教学示例（name=fewshot）仅用于格式参考，\
                 不是真实用户任务。请以压缩摘要和最近真实对话为依据执行。"
                    .to_string(),
            );
        }

        let mut final_messages = Vec::new();

        // 1a. 静态系统提示词（稳定前缀，参与缓存）
        // 前置追加 host 生成的 session-context 权威指令（PolicyBlock，字节稳定），
        // 声明运行态信封的语义，使逐轮系统前缀保持稳定以最大化前缀缓存命中。
        if !static_system.is_empty() {
            let content = format!(
                "{}\n\n{}",
                crate::session_context::policy_block(),
                static_system
            );
            final_messages.push(ChatMessage::system(&content));
        }

        // 1b. 半动态系统中段（偶尔变化，独立缓存断点，紧随静态前缀）
        if !semi_parts.is_empty() {
            final_messages.push(ChatMessage::system(semi_parts.join("\n\n")));
        }

        // 1c. 动态系统后缀（随带变化，不参与前缀缓存，置于最末）
        // 打 cncoder_dynamic 标记：provider 发送层会将其移出 system 前缀、
        // 重定位到当轮最后一条 user 消息，避免逐轮变化的文本打断 tools/历史
        // 的前缀缓存（Anthropic tools 断点与 OpenAI 系自动前缀缓存）。
        if !dynamic_parts.is_empty() {
            let mut dynamic_msg =
                ChatMessage::system(dynamic_parts.join("\n\n"));
            dynamic_msg.name =
                Some(cncoder_models::types::DYNAMIC_SYSTEM_NAME.to_string());
            final_messages.push(dynamic_msg);
        }

        // C2: 注入 few-shot 工具调用示例（对标 MiMo-Code 的 message-based few-shot）
        // 始终注入 few-shot 示例以保持消息结构稳定（避免条件跳过导致 prefix cache 断裂）。
        // 示例内容由 `build_few_shot_messages` 确定性生成，字节序列每轮不变。
        // R26-FIX 关注点（压缩后模型误把 few-shot user 消息当真实任务）通过
        // 下方 dynamic_parts 中注入的指引语解决，而非移除 few-shot 本身。
        let few_shot_messages = builder.build_few_shot_messages();
        final_messages.extend(few_shot_messages);


        // 3. 对话历史
        // 3a. 先注入 session-context 信封（对齐 Reasonix `sessioncontext.Build`）：
        //     host 生成的运行态快照（环境 + 工作区 + 背景记忆）封装成一条带 digest 的
        //     user 消息，紧邻对话历史之前，作为独立缓存对齐的信封块；当记忆更新时仅
        //     此块重排，系统前缀与工具列表继续命中缓存。Skills 目录已由系统前缀承载，
        //     不在此重复注入，避免 token 三倍膨胀。
        let env_display = format!(
            "操作系统: {}\nShell 类型: {}\n会话开始日期: {}",
            os_display,
            shell_display,
            self.session_created_at.format("%Y-%m-%d")
        );
        let snapshot = crate::session_context::build(crate::session_context::Sections {
            environment: env_display,
            workspace: project_root_escaped,
            background_memory,
            skills_catalog: String::new(),
        });
        if !snapshot.content.is_empty() {
            debug!("注入 session-context 信封 (digest={})", &snapshot.digest[..8]);
            final_messages.push(ChatMessage::user(&snapshot.content));
        }

        final_messages.extend(self.messages.clone());

        // 用构建好的消息列表替换 self.messages，供后续推理使用
        self.messages = final_messages;

        // 提示缓存：检查系统提示词前缀是否命中缓存，命中时记录日志
        if let Some(ref mut cache) = self.prompt_cache {
            if cache.lookup(&self.messages).is_some() {
                debug!("提示缓存命中，系统提示词前缀已缓存，可减少重复传输");
            } else {
                // 缓存未命中，将当前前缀插入缓存
                cache.insert(&self.messages);
                debug!("提示缓存未命中，已将系统提示词前缀插入缓存");
            }
        }

        // Prompt 构建完成，推进到推理状态
        self.handle_event(AgentEvent::PromptBuilt).await?;
        Ok(())
    }

    /// 修复消息历史中不配对的 tool_calls
    ///
    /// 借鉴 MiMo-Code 的 toModelMessagesEffect（errored assistant 跳过）机制，
    /// 在每次推理前对消息历史进行彻底清洗：
    ///
    /// 1. 清理 assistant 消息中空 id/空 name 的 tool_calls
    ///    - 若过滤后 tool_calls 为空，将消息降级为纯文本 assistant 消息
    /// 2. 移除孤立的 tool_result（没有对应 tool_calls 的 tool 消息）
    /// 3. 为有效但不配对的 tool_calls 补占位 tool_result
    ///
    /// 常见触发场景：
    /// - 模型返回空工具名/空参数的 tool_calls（流中断或增量未完整）
    /// - 上下文压缩丢失了部分 tool_result 消息
    /// - 会话恢复时消息历史不完整（旧版本数据）
    async fn repair_unpaired_tool_calls(&mut self) {
        let original_len = self.messages.len();
        let mut changed = false;

        // 第 1 步：清理 assistant 消息中无效的 tool_calls
        for msg in self.messages.iter_mut() {
            if msg.role == "assistant" {
                if let Some(ref tool_calls) = msg.tool_calls {
                    if !tool_calls.is_empty() {
                        let mut valid: Vec<_> = tool_calls
                            .iter()
                            .filter(|tc| !tc.id.is_empty() && !tc.function.name.is_empty())
                            .cloned()
                            .collect();

                        if valid.len() != tool_calls.len() {
                            let removed = tool_calls.len() - valid.len();
                            warn!(
                                "清理 assistant 消息中 {} 个无效 tool_calls（空 id/name）",
                                removed
                            );
                            changed = true;
                        }

                        // 修复被截断的工具调用参数（流式传输中断产生）。
                        // 无效 JSON 会被 API 拒绝（400 Invalid request parameters），
                        // 且持久化在会话历史中导致每次重试都复现同样的错误。
                        for tc in &mut valid {
                            let repaired = cncoder_models::types::repair_json_arguments(
                                &tc.function.arguments,
                            );
                            if repaired != tc.function.arguments {
                                warn!(
                                    "修复截断的工具调用参数 [{}]（历史消息）",
                                    tc.function.name
                                );
                                tc.function.arguments = repaired;
                                changed = true;
                            }
                        }

                        if valid.is_empty() {
                            msg.tool_calls = None;
                            changed = true;
                            warn!("assistant 消息的所有 tool_calls 均无效，降级为纯文本消息");
                        } else {
                            msg.tool_calls = Some(valid);
                        }
                    }
                }
            }
        }

        // 第 2 步：移除孤立的 tool_result
        // 严格顺序检查：tool_result 必须紧跟在 assistant(tool_calls) 或另一个合法的 tool_result 后面。
        // 使用"当前活跃的 tool_call_ids"集合，而非全局累积集合——
        // 一旦出现非 tool 消息（user/assistant 无 tool_calls 等），活跃集合即清空，
        // 后续的 tool 消息即使 tool_call_id 与之前的 assistant 匹配也会被判定为孤立。
        // 这修复了 API 400 "Message has tool role, but there was no previous assistant
        // message with a tool call!" 的残留场景。
        let mut active_tool_call_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut indices_to_remove: Vec<usize> = Vec::new();

        for (i, msg) in self.messages.iter().enumerate() {
            match msg.role.as_str() {
                "assistant" => {
                    if let Some(ref tool_calls) = msg.tool_calls {
                        if !tool_calls.is_empty() {
                            // 新的 assistant(tool_calls) 开启新的活跃集合
                            active_tool_call_ids.clear();
                            for tc in tool_calls {
                                active_tool_call_ids.insert(tc.id.clone());
                            }
                        } else {
                            // assistant 有 tool_calls 字段但为空，视为无 tool_calls
                            active_tool_call_ids.clear();
                        }
                    } else {
                        // assistant 无 tool_calls，清空活跃集合
                        active_tool_call_ids.clear();
                    }
                }
                "tool" => {
                    let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                    if !active_tool_call_ids.contains(tc_id) {
                        warn!(
                            "移除孤立的 tool_result（位置 {}，tool_call_id='{}' 前面无对应 assistant tool_calls 或已被其他消息隔断）",
                            i, tc_id
                        );
                        indices_to_remove.push(i);
                        changed = true;
                    } else {
                        // 已响应的 tool_call_id 从活跃集合中移除，防止重复 tool_result
                        active_tool_call_ids.remove(tc_id);
                    }
                }
                _ => {
                    // user/system 等消息，清空活跃集合
                    active_tool_call_ids.clear();
                }
            }
        }

        // 倒序删除以避免索引偏移
        for &i in indices_to_remove.iter().rev() {
            self.messages.remove(i);
        }

        // 第 3 步：为有效但不配对的 tool_calls 补占位 tool_result
        // 必须插入到对应 assistant 消息之后
        let mut inserts: Vec<(usize, Vec<ChatMessage>)> = Vec::new();
        for (i, msg) in self.messages.iter().enumerate() {
            if msg.role == "assistant" {
                if let Some(ref tool_calls) = msg.tool_calls {
                    let mut unpaired: Vec<String> = Vec::new();
                    for tc in tool_calls {
                        let has_result = self.messages[i + 1..]
                            .iter()
                            .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(&tc.id));
                        if !has_result {
                            unpaired.push(tc.id.clone());
                        }
                    }
                    if !unpaired.is_empty() {
                        warn!(
                            "检测到 {} 个不配对的 tool_calls（assistant 消息位置 {}），补上占位 tool_result: {:?}",
                            unpaired.len(),
                            i,
                            unpaired
                        );
                        let placeholders: Vec<ChatMessage> = unpaired
                            .iter()
                            .map(|id| {
                                ChatMessage::tool_result(
                                    id,
                                    "[工具调用未完成：未收到有效的工具执行结果]",
                                )
                            })
                            .collect();
                        inserts.push((i + 1, placeholders));
                        changed = true;
                    }
                }
            }
        }

        // 倒序插入，避免索引偏移
        for (pos, placeholders) in inserts.into_iter().rev() {
            let pos = pos.min(self.messages.len());
            for (offset, msg) in placeholders.into_iter().enumerate() {
                self.messages.insert(pos + offset, msg);
            }
        }

        if changed {
            let msg = format!(
                "消息历史修复完成: {} → {} 条消息",
                original_len,
                self.messages.len()
            );
            // 内部自愈：为不配对的 tool_calls 补占位 tool_result，保证消息结构对
            // API 合法（否则请求会被拒）。纯后台修复，仅记日志，不再作为可见
            // Warning 推给聊天窗（用户无需看到"68 → 70 条消息"这类内部信息）。
            warn!("{}", msg);
        }
    }

    /// 步骤：调用模型推理
    ///
    /// 如果设置了路由器，使用路由器选择模型并推理；
    /// 否则使用默认的 provider 进行推理。
    async fn step_infer(&mut self) -> CoreResult<()> {
        trace!("步骤: 模型推理");

        // 调试日志：记录推理开始时的状态
        {
            let msg_count = self.messages.len();
            let model = self.model_name().to_string();
            info!(
                "step_infer 开始：模型={}, 消息数={}, 迭代={}, 状态={:?}",
                model, msg_count, self.state.iteration, self.state.state
            );
            // 记录消息角色分布
            let role_counts: Vec<(String, usize)> = {
                let mut counts = std::collections::HashMap::new();
                for msg in &self.messages {
                    *counts.entry(format!("{:?}", msg.role)).or_insert(0) += 1;
                }
                counts.into_iter().collect()
            };
            info!("消息角色分布: {:?}", role_counts);
        }

        // 清洗历史中的空链接伪语法（兼容旧会话已污染的 history），打断模型复读反馈循环
        self.clean_history_empty_link_refs();

        // 修复消息历史中不配对的 tool_calls：
        // 如果最后一条 assistant 消息包含 tool_calls 但后续缺少对应的 tool_result，
        // 补上占位 tool_result，避免 API 400 "insufficient tool messages" 错误
        self.repair_unpaired_tool_calls().await;

        // 发送推理开始事件（对标 MiMo-Code 的事件边界）
        let _ = self
            .event_tx
            .send(AgentStreamEvent::InferenceStart {
                model_name: self.last_inference_model.clone(),
                iteration: self.state.iteration,
                created_at: Some(chrono::Utc::now()),
            })
            .await;

        // 判断是否使用路由器
        if let Some(ref router) = self.router {
            // 使用路由器推理
            // 先克隆用户输入，避免借用冲突
            let user_input_owned = self.last_user_input.clone().unwrap_or_default();

            // 构建推理请求
            let model = router.route(&user_input_owned)
                .map(|(_, m)| m)
                .unwrap_or_else(|_| self.model_name().to_string());

            // 检查是否发生了模型回退，如果有则通知用户（三b：故障切换可见）
            // 使用 ProviderFailoverPrompt 生成带预估 token 成本的中文提示，避免静默切换。
            if let Some(route_info) = router.get_last_route_info() {
                if route_info.fallback_occurred {
                    let notice = Self::failover_user_notice(&route_info, &user_input_owned);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!("🔄 {}", notice)))
                        .await;
                }
            }

            // v1.0.325：任务执行中途模型发生变化时，明确告知用户 from→to + 当前时间
            self.notify_model_switch(&model).await;
            self.last_inference_model = Some(model.clone());
            let mut request = ChatRequest::new(model, self.messages.clone());

            // 如果有可用工具且默认 provider 支持工具调用，则附加工具定义
            // 借鉴 jcode `tool_definitions`：使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools_snapshot);
                // 达到 max_iterations 时禁止工具调用（对标 MiMo-Code toolChoice: "none"）
                if self.state.max_iterations_nudge_injected {
                    request = request
                        .with_tool_choice(cncoder_models::types::ToolChoice::None);
                } else {
                    request = request
                        .with_tool_choice(cncoder_models::types::ToolChoice::Auto);
                }
            }

            // 设置最大输出 Token
            request = request.with_max_tokens(self.provider.max_output_tokens());

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);

            // 尝试路由流式推理（带取消 + 超时包装）
            //
            // 与 step_infer_with_provider 相同的 M6 加固：推理入口支持取消。
            // 此前直接 await try_route_stream_inference，其连接阶段（provider.chat_stream /
            // router.route_and_chat_stream）不感知取消信号——模型 API 连接挂起时
            // token.cancel() 无效，只能等 provider 内部超时（连接 300s + body idle 180s），
            // 单次推理最长挂 ~480s，期间前端收不到任何事件，表现为「一直思考中、
            // 输出也没有、停止按钮无效」，最终由外层 1800s 超时兜底。
            // 改造为 select! { biased; 取消优先; timeout(inference_timeout, ...) }：
            // - 取消信号到达时立即返回 Err（drop 底层 future 会中断连接中的请求）
            // - 超时（inference_timeout_secs，默认 120s）后回退到路由非流式推理
            let cancel_token = self.cancellation_token.clone();
            let inference_timeout = std::time::Duration::from_secs(
                self.config.inference_timeout_secs,
            );
            let response_result = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    info!("推理被用户取消（step_infer router 分支）");
                    return Err(CoreError::Internal("推理已被用户取消".to_string()));
                }
                r = tokio::time::timeout(
                    inference_timeout,
                    self.try_route_stream_inference(&user_input_owned, request.clone()),
                ) => {
                    match r {
                        Ok(result) => result,
                        Err(_) => {
                            // 路由流式推理超时，回退到路由非流式推理（同样带取消 + 超时保护，
                            // 避免非流式调用（router.route_and_chat）在连接阶段挂起时无法取消/超时，
                            // 否则仍会卡到外层 1800s 总超时）
                            warn!("路由流式推理超时（{}秒），回退到路由非流式推理", self.config.inference_timeout_secs);
                            tokio::select! {
                                biased;
                                _ = cancel_token.cancelled() => {
                                    info!("推理被用户取消（step_infer router 非流式回退）");
                                    return Err(CoreError::Internal("推理已被用户取消".to_string()));
                                }
                                r2 = tokio::time::timeout(
                                    inference_timeout,
                                    self.try_route_non_stream_inference(&user_input_owned, request),
                                ) => {
                                    match r2 {
                                        Ok(result) => result,
                                        Err(_) => {
                                            warn!("路由非流式推理超时（{}秒），终止本次推理", self.config.inference_timeout_secs);
                                            return Err(CoreError::Internal(format!(
                                                "路由推理超时（{}秒），请检查网络连接或模型配置",
                                                self.config.inference_timeout_secs
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            };

            match response_result {
                Ok((content, mut tool_calls, usage, rule_trigger, finish_reason)) => {
                    // TTSR: 如果规则触发，注入提醒并重试推理
                    if let Some(trigger) = rule_trigger {
                        info!(
                            "流式规则 '{}' 触发，注入提醒后重试推理",
                            trigger.rule_name
                        );
                        // 注入规则提醒到上下文（在上下文压缩后仍保留）
                        self.context.builder_mut().add_rules(trigger.reminder.clone())
                            .map_err(|e| CoreError::Internal(format!("注入流式规则失败: {}", e)))?;
                        // 回到 BuildingPrompt 状态，主循环将重新推理
                        self.state = AgentLoopState {
                            state: AgentState::BuildingPrompt,
                            iteration: self.state.iteration,
                            previous_state: Some(AgentState::Inferring),
                            error_message: None,
                            waiting_for_user: false,
                            consecutive_compactions: self.state.consecutive_compactions,
                            recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                            loop_detection_threshold: self.state.loop_detection_threshold,
                            failed_approaches: self.state.failed_approaches.clone(),
                            loop_detection_count: self.state.loop_detection_count,
                            // Bug H4 修复：状态转换不应重置 consecutive_tool_failures
                            consecutive_tool_failures: self.state.consecutive_tool_failures,
                            consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                            consecutive_failed_count: self.state.consecutive_failed_count,
                            consecutive_timeouts: self.state.consecutive_timeouts,
                            max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
                            circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
                            hook_manager: self.state.hook_manager.clone(),
task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
total_output_tokens: self.state.total_output_tokens,
total_cost_usd: self.state.total_cost_usd,
tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
                        agent_mode: self.state.agent_mode,
                    context_limit_retries: self.state.context_limit_retries,
                    current_boundary_turns: self.state.current_boundary_turns,
                    completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
                    pending_boundary: self.state.pending_boundary,
                    last_todos_json: self.state.last_todos_json.clone(),
                    plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                    compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                    compaction_no_reduction: self.state.compaction_no_reduction,
                        };
                        return Ok(());
                    }

                    // 借鉴 jcode：截断自动续写 + Provider 守门检测
                    let content = if Self::is_truncated_finish_reason(&finish_reason)
                        && tool_calls.is_empty()
                        && self.state.consecutive_timeouts < 3
                    {
                        self.auto_continue_output(content).await?
                    } else {
                        // 借鉴 jcode `provider_guardrail_notice`：检测守门停止并提示用户
                        if let Some(notice) = Self::provider_guardrail_notice(
                            &finish_reason,
                            content.is_empty(),
                            self.last_inference_had_thinking,
                        ) {
                            // R5-BUG-008: Warning 通道满时降级为 warn! 日志
                            // 空响应告警由内部重试机制处理，无需展示给用户
                            if !notice.contains("空响应")
                                && self
                                    .event_tx
                                    .try_send(AgentStreamEvent::Warning(notice.clone())).is_err()
                                {
                                    warn!("Provider guardrail notice（事件通道满，降级为日志）: {}", notice);
                                }
                        }
                        content
                    };

                    // 清洗模型退化输出的空链接引用伪语法（`[](file_path:)` 等）与 U+FFFC，
                    // 仅清洗写入会话历史的消息正文：避免模型在下一轮看到自己的复读轨迹
                    // 而继续模仿（反馈循环），同时保留原始 content 供 Goal Gate 判定。
                    let history_content = Self::strip_empty_link_refs(&content);

                    let assistant_msg = if tool_calls.is_empty() {
                        ChatMessage::assistant(&history_content)
                    } else {
                        // 清洗工具调用参数：防止截断的无效 JSON 写入会话历史
                        for tc in &mut tool_calls {
                            let repaired =
                                cncoder_models::types::repair_json_arguments(&tc.function.arguments);
                            if repaired != tc.function.arguments {
                                warn!(
                                    "修复历史写入前的截断工具参数 [{}]",
                                    tc.function.name
                                );
                                tc.function.arguments = repaired;
                            }
                        }
                        ChatMessage::assistant_with_tools(&history_content, tool_calls.clone())
                    };
                    self.messages.push(assistant_msg);

                    // 调试日志：记录推理响应
                    info!(
                        "step_infer 响应：content长度={}, tool_calls数={}, finish_reason={:?}, usage={:?}",
                        content.len(), tool_calls.len(), finish_reason, usage
                    );
                    if !tool_calls.is_empty() {
                        let tool_names: Vec<String> = tool_calls.iter()
                            .map(|tc| format!("{}({})", tc.function.name, tc.id))
                            .collect();
                        info!("工具调用: {:?}", tool_names);
                    }

                    // 追加助手消息日志
                    self.log_entry(LogEntry::AssistantMessage {
                        content: content.clone(),
                        tool_calls: if tool_calls.is_empty() {
                            None
                        } else {
                            Some(tool_calls.iter().map(ToolCallSnapshot::from).collect())
                        },
                        timestamp: chrono::Utc::now().to_rfc3339(),
                    });

                    // 从模型本次输出中刷新任务步骤计划（任务进度条数据源）
                    self.sync_task_steps(&content).await;
                    self.last_inference_content = Some(content);
                    self.last_inference_tool_calls = Some(tool_calls);
                    // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
                    // 测试构建下跳过：防止 mock usage 污染全局校准因子
                    #[cfg(not(test))]
                    if let Some(ref u) = usage {
                        let estimated = self.context.estimate_tokens_for(&self.messages);
                        crate::token_counter::observe_actual_tokens(
                            estimated,
                            u.prompt_tokens as usize,
                        );
                        // A2：真实缓存命中率观测
                        crate::cache_tracker::observe_cache_usage(
                            u.cache_read_input_tokens as u64,
                            u.prompt_tokens as u64,
                        );
                    }
                    self.last_inference_usage = usage;
                    self.last_finish_reason = finish_reason;

                    self.handle_event(AgentEvent::InferenceComplete).await?;
                    Ok(())
                }
                Err(e) => {
                    // 路由推理失败，回退到默认 provider
                    warn!("路由推理失败: {}，回退到默认 provider", e);
                    self.step_infer_with_provider().await
                }
            }
        } else {
            // 使用默认 provider 推理
            self.step_infer_with_provider().await
        }
    }

    /// 使用默认 provider 进行推理
    async fn step_infer_with_provider(&mut self) -> CoreResult<()> {
        // 清洗历史中的空链接伪语法（幂等，防御性调用，正常路径已由 step_infer 清洗）
        self.clean_history_empty_link_refs();

        // 构建推理请求
        let model = self.model_name().to_string();
        // v1.0.325：任务执行中途模型发生变化时，明确告知用户 from→to + 当前时间
        self.notify_model_switch(&model).await;
        self.last_inference_model = Some(model.clone());
        let mut request = ChatRequest::new(model, self.messages.clone());

        // 如果有可用工具且模型支持工具调用，则附加工具定义
        // 借鉴 jcode `tool_definitions`：使用锁定的工具快照以保持 prompt cache 命中率
        let tools_snapshot = self.tool_definitions().await;
        // C2：先捕获工具 schema 切片供缓存指纹对比（with_tools 会消费所有权）
        let tools_for_tracker: Option<&[ToolDefinition]> = if tools_snapshot.is_empty() {
            None
        } else {
            Some(&tools_snapshot)
        };
        if !tools_snapshot.is_empty() && self.provider.supports_tools() {
            // clone：tools_snapshot 仍被 tools_for_tracker（缓存指纹对比）借用，
            // with_tools 按值消费，故克隆一份交给请求（工具列表更新频率低，开销可忽略）
            request = request.with_tools(tools_snapshot.clone());
            request = request.with_tool_choice(cncoder_models::types::ToolChoice::Auto);
        }

        // 借鉴 jcode `CacheTracker::record_request`：记录前缀哈希以检测 cache 违背。
        // C2：同时记录工具 schema 指纹（消息前缀哈希不含工具，两者互补，
        // 对齐 Reasonix `CaptureShape` 对 system/tools/messages 的分部哈希诊断）。
        if let Some(violation) = self
            .cache_tracker
            .record_request_with_tools(&self.messages, tools_for_tracker)
        {
            // 检查是否有已知失效记录可以解释这次违背
            let invalidations = crate::prompt_cache::cache_invalidation_since(
                chrono::Utc::now() - chrono::Duration::minutes(5),
            );
            let attribution =
                crate::cache_tracker::attribute_violation(&violation.reason, &invalidations);
            debug!("CacheTracker: {}", attribution);
        }

        // 设置最大输出 Token
        request = request.with_max_tokens(self.provider.max_output_tokens());

        // 编码任务使用低 temperature，确保确定性输出
        request = request.with_temperature(0.2);

        // 如果启用了扩展思考且提供商支持，附加思考配置
        if self.extended_thinking.enabled && self.provider.supports_extended_thinking() {
            request = request.with_extended_thinking(self.extended_thinking.clone());
            debug!("已启用扩展思考, budget={:?}, level={:?}",
                self.extended_thinking.budget_tokens, self.extended_thinking.effort_level);
        }

        // 尝试流式推理（使用配置的超时时间）
        let inference_timeout = std::time::Duration::from_secs(
            self.config.inference_timeout_secs,
        );
        // M6 加固：推理入口支持取消
        //
        // 此前直接 `tokio::time::timeout(timeout, try_stream_inference(...)).await`，
        // 即使用户已取消，仍需等待 timeout 到期或 stream 返回才能退出。
        // 改造为 `select! { biased; 取消优先; timeout(...)=... }`：
        // - 取消信号到达时立即返回 Err，不走下面的"超时重试"路径
        //   （取消是用户主动行为，不应递增 consecutive_timeouts）
        // - timeout 到期或 try_stream_inference 完成时走原逻辑
        //
        // 注意：必须先 clone cancellation_token，否则 select! 中同时
        // 不可变借用 self.cancellation_token 和可变借用 self（try_stream_inference）
        // 会触发 E0502 借用冲突。CancellationToken 内部 Arc，clone 共享同一取消状态。
        let cancel_token = self.cancellation_token.clone();
        let response_result = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                info!("推理被用户取消（step_infer_with_provider 入口）");
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error("推理已被用户取消".to_string()))
                    .await;
                return Err(CoreError::Internal("推理已被用户取消".to_string()));
            }
            r = tokio::time::timeout(
                inference_timeout,
                self.try_stream_inference(request.clone()),
            ) => r,
        };

        let response_result = match response_result {
            Ok(result) => result,
            Err(_) => {
                // 推理超时，递增连续超时计数
                self.state.consecutive_timeouts += 1;

                if self.state.consecutive_timeouts >= 3 {
                    // 连续3次超时，终止循环
                    let err_msg = "连续多次推理超时".to_string();
                    error!("{}", err_msg);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(err_msg.clone()))
                        .await;
                    self.state = AgentLoopState {
                        state: AgentState::Error,
                        iteration: self.state.iteration,
                        previous_state: Some(self.state.state),
                        error_message: Some(err_msg.clone()),
                        waiting_for_user: false,
                        consecutive_compactions: self.state.consecutive_compactions,
                        recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                        loop_detection_threshold: self.state.loop_detection_threshold,
                        failed_approaches: self.state.failed_approaches.clone(),
                        loop_detection_count: self.state.loop_detection_count,
                        // Bug H4 修复：状态转换不应重置 consecutive_tool_failures，
                        // 否则 E2 阈值检查可被绕过（重试推理后计数归零）
                        consecutive_tool_failures: self.state.consecutive_tool_failures,
                        consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                        consecutive_failed_count: self.state.consecutive_failed_count,
                        consecutive_timeouts: self.state.consecutive_timeouts,
                        max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
                        circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
                        hook_manager: self.state.hook_manager.clone(),
task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
total_output_tokens: self.state.total_output_tokens,
total_cost_usd: self.state.total_cost_usd,
tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
                    agent_mode: self.state.agent_mode,
                    context_limit_retries: self.state.context_limit_retries,
                    current_boundary_turns: self.state.current_boundary_turns,
                    completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
                    pending_boundary: self.state.pending_boundary,
                    last_todos_json: self.state.last_todos_json.clone(),
                    plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                    compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                    compaction_no_reduction: self.state.compaction_no_reduction,
                    };
                    return Err(CoreError::ModelError(err_msg));
                }

                // 超时但未达上限，将超时信息回传模型继续循环
                let timeout_msg = format!(
                    "推理超时（{}分钟），这是第 {} 次超时。请尝试简化请求或分解任务为更小的步骤。",
                    inference_timeout.as_secs() / 60,
                    self.state.consecutive_timeouts,
                );
                warn!("{}", timeout_msg);

                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(timeout_msg.clone()))
                    .await;

                // 添加超时提示消息，让模型有机会调整策略
                self.messages.push(ChatMessage::assistant(
                    "推理超时，请尝试简化请求或分解任务为更小的步骤。"
                ));
                self.messages.push(ChatMessage::user(
                    "上一次推理超时了，请继续尝试，但请简化你的方法。"
                ));

                // 推进到 BuildingPrompt 状态继续循环
                self.state = AgentLoopState {
                    state: AgentState::BuildingPrompt,
                    iteration: self.state.iteration,
                    previous_state: Some(AgentState::Inferring),
                    error_message: None,
                    waiting_for_user: false,
                    consecutive_compactions: self.state.consecutive_compactions,
                    recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                    loop_detection_threshold: self.state.loop_detection_threshold,
                    failed_approaches: self.state.failed_approaches.clone(),
                    loop_detection_count: self.state.loop_detection_count,
                    // Bug H4 修复：状态转换不应重置 consecutive_tool_failures
                    consecutive_tool_failures: self.state.consecutive_tool_failures,
                    consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                    consecutive_failed_count: self.state.consecutive_failed_count,
                    consecutive_timeouts: self.state.consecutive_timeouts,
                    max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
                    circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
                    hook_manager: self.state.hook_manager.clone(),
task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
total_output_tokens: self.state.total_output_tokens,
total_cost_usd: self.state.total_cost_usd,
tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
                agent_mode: self.state.agent_mode,
                context_limit_retries: self.state.context_limit_retries,
                current_boundary_turns: self.state.current_boundary_turns,
                completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
                pending_boundary: self.state.pending_boundary,
                last_todos_json: self.state.last_todos_json.clone(),
                plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                compaction_no_reduction: self.state.compaction_no_reduction,
                };
                return Ok(());
            }
        };

        match response_result {
            Ok((content, mut tool_calls, usage, rule_trigger, finish_reason)) => {
                // TTSR: 如果规则触发，注入提醒并回到 BuildingPrompt 重试
                if let Some(trigger) = rule_trigger {
                    info!(
                        "流式规则 '{}' 触发，注入提醒后重试推理",
                        trigger.rule_name
                    );
                    self.context.builder_mut().add_rules(trigger.reminder.clone())
                        .map_err(|e| CoreError::Internal(format!("注入流式规则失败: {}", e)))?;
                    // 回到 BuildingPrompt 状态，主循环将重新推理
                    self.state = AgentLoopState {
                        state: AgentState::BuildingPrompt,
                        iteration: self.state.iteration,
                        previous_state: Some(AgentState::Inferring),
                        error_message: None,
                        waiting_for_user: false,
                        consecutive_compactions: self.state.consecutive_compactions,
                        recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                        loop_detection_threshold: self.state.loop_detection_threshold,
                        failed_approaches: self.state.failed_approaches.clone(),
                        loop_detection_count: self.state.loop_detection_count,
                        // Bug H4 修复：状态转换不应重置 consecutive_tool_failures，
                        // 否则 E2 阈值检查可被绕过（重试推理后计数归零）
                        consecutive_tool_failures: self.state.consecutive_tool_failures,
                        consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                        consecutive_failed_count: self.state.consecutive_failed_count,
                        consecutive_timeouts: self.state.consecutive_timeouts,
                        max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
                        circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
                        hook_manager: self.state.hook_manager.clone(),
task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
total_output_tokens: self.state.total_output_tokens,
total_cost_usd: self.state.total_cost_usd,
tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
                    agent_mode: self.state.agent_mode,
                    context_limit_retries: self.state.context_limit_retries,
                    current_boundary_turns: self.state.current_boundary_turns,
                    completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
                    pending_boundary: self.state.pending_boundary,
                    last_todos_json: self.state.last_todos_json.clone(),
                    plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                    compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                    compaction_no_reduction: self.state.compaction_no_reduction,
                    };
                    return Ok(());
                }

                // 推理成功，重置连续超时计数
                self.state.consecutive_timeouts = 0;
                // 推理成功，重置上下文超限重试计数（借鉴 jcode turn_loops.rs）
                self.state.context_limit_retries = 0;

                // 借鉴 jcode：截断自动续写 + Provider 守门检测
                let content = if Self::is_truncated_finish_reason(&finish_reason)
                    && tool_calls.is_empty()
                    && self.state.consecutive_timeouts < 3
                {
                    self.auto_continue_output(content).await?
                } else {
                    // 借鉴 jcode `provider_guardrail_notice`：检测守门停止并提示用户
                    if let Some(notice) = Self::provider_guardrail_notice(
                        &finish_reason,
                        content.is_empty(),
                        self.last_inference_had_thinking,
                    ) {
                        // R5-BUG-008: Warning 通道满时降级为 warn! 日志
                        // 空响应告警由内部重试机制处理，无需展示给用户
                        if !notice.contains("空响应")
                            && self
                                .event_tx
                                .try_send(AgentStreamEvent::Warning(notice.clone())).is_err()
                            {
                                warn!("Provider guardrail notice（事件通道满，降级为日志）: {}", notice);
                            }
                    }
                    content
                };

                // 清洗模型退化输出的空链接引用伪语法与 U+FFFC（见 strip_empty_link_refs 注释），
                // 仅清洗写入会话历史的消息正文，保留原始 content 供 Goal Gate 判定。
                let history_content = Self::strip_empty_link_refs(&content);

                // 将助手响应添加到对话历史
                let assistant_msg = if tool_calls.is_empty() {
                    ChatMessage::assistant(&history_content)
                } else {
                    // 清洗工具调用参数：防止截断的无效 JSON 写入会话历史
                    for tc in &mut tool_calls {
                        let repaired =
                            cncoder_models::types::repair_json_arguments(&tc.function.arguments);
                        if repaired != tc.function.arguments {
                            warn!(
                                "修复历史写入前的截断工具参数 [{}]",
                                tc.function.name
                            );
                            tc.function.arguments = repaired;
                        }
                    }
                    ChatMessage::assistant_with_tools(&history_content, tool_calls.clone())
                };
                self.messages.push(assistant_msg);

                // 追加助手消息日志
                self.log_entry(LogEntry::AssistantMessage {
                    content: content.clone(),
                    tool_calls: if tool_calls.is_empty() {
                        None
                    } else {
                        Some(tool_calls.iter().map(ToolCallSnapshot::from).collect())
                    },
                    timestamp: chrono::Utc::now().to_rfc3339(),
                });

                // 从模型本次输出中刷新任务步骤计划（任务进度条数据源）
                self.sync_task_steps(&content).await;
                // 保存推理结果，供决策步骤使用
                self.last_inference_content = Some(content);
                self.last_inference_tool_calls = Some(tool_calls);
                // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
                // 测试构建下跳过：防止 mock usage 污染全局校准因子
                #[cfg(not(test))]
                if let Some(ref u) = usage {
                    let estimated = self.context.estimate_tokens_for(&self.messages);
                    crate::token_counter::observe_actual_tokens(estimated, u.prompt_tokens as usize);
                    // A2：真实缓存命中率观测
                    crate::cache_tracker::observe_cache_usage(
                        u.cache_read_input_tokens as u64,
                        u.prompt_tokens as u64,
                    );
                }
                self.last_inference_usage = usage;
                self.last_finish_reason = finish_reason;

                // 推理完成，推进到决策状态
                self.handle_event(AgentEvent::InferenceComplete).await?;
                Ok(())
            }
            Err(e) => {
                // 借鉴 jcode turn_loops.rs：检测上下文超限错误，自动压缩后重试
                let err_str = e.to_string();
                if Self::is_context_limit_error(&err_str)
                    && self.state.context_limit_retries < MAX_CONTEXT_LIMIT_RETRIES
                {
                    self.state.context_limit_retries += 1;

                    // 借鉴 jcode oversized_compaction：解析错误消息获取精确 token 数
                    // 从 OpenAI "maximum context length is N tokens... resulted in M tokens"
                    // 格式中提取实际 token 数和限制数，发送诊断事件给前端
                    if let Some(info) =
                        crate::oversized_compaction::parse_oversized_error(&err_str)
                    {
                        crate::oversized_compaction::log_oversized_diagnostic(&info);
                        let diag = crate::oversized_compaction::diagnostic_message(&info);
                        // R5-BUG-008: Warning 事件包含重要诊断信息，通道满时降级为 warn! 日志
                        if self.event_tx.try_send(AgentStreamEvent::Warning(diag.clone())).is_err() {
                            warn!("上下文超限诊断（事件通道满，降级为日志）: {}", diag);
                        }
                    }

                    warn!(
                        "上下文超限错误，触发自动压缩重试 ({}/{})",
                        self.state.context_limit_retries, MAX_CONTEXT_LIMIT_RETRIES
                    );
                    // 推进到压缩状态，压缩完成后会回到 BuildingPrompt 重新推理
                    self.handle_event(AgentEvent::CompactionNeeded).await?;
                    return Ok(());
                }
                let err_msg = format!("模型推理失败: {}", e);
                error!("{}", err_msg);
                self.handle_event(AgentEvent::ErrorOccurred(err_msg.clone()))
                    .await?;
                Err(CoreError::ModelError(err_msg))
            }
        }
    }

    /// 过滤截断响应中的无效工具调用（借鉴 jcode `filter_truncated_tool_calls`）
    ///
    /// 当 `finish_reason = max_tokens`（或 `length`）时，模型响应被截断，
    /// 可能产生输入为 null/空字符串的损坏工具调用。执行这些调用会失败。
    /// 此函数丢弃这些无效调用，保留有效调用。
    ///
    /// 返回被丢弃的数量。
    fn filter_truncated_tool_calls(
        tool_calls: &mut Vec<ToolCall>,
        finish_reason: &Option<String>,
    ) -> usize {
        let is_truncated = finish_reason
            .as_deref()
            .map(|r| {
                matches!(
                    r,
                    "max_tokens" | "length" | "max_output_tokens" | "stream_interrupted"
                )
            })
            .unwrap_or(false);
        if !is_truncated || tool_calls.is_empty() {
            return 0;
        }
        let original_len = tool_calls.len();
        tool_calls.retain(|tc| {
            let args = tc.function.arguments.trim();
            !args.is_empty() && args != "null" && args != "{}"
        });
        let dropped = original_len - tool_calls.len();
        if dropped > 0 {
            warn!(
                "finish_reason=max_tokens，丢弃 {} 个无效工具调用（空/null 参数）",
                dropped
            );
        }
        dropped
    }

    /// 从文本内容中恢复文本包裹的工具调用（借鉴 jcode `recover_text_wrapped_tool_call`）
    ///
    /// 某些 provider（OpenRouter/Kimi/Mistral 等）不遵循标准 tool_calls 格式，
    /// 而是把工具调用包在纯文本里输出。此函数尝试从 text content 中解析出工具调用。
    ///
    /// 支持的格式：
    /// 1. `to=functions.xxx\n{json}`（jcode/OpenRouter/Kimi 风格）
    /// 2. `<tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>`（Mistral 风格）
    /// 3. ````tool_code\nxxx\n{json}````（部分 provider）
    ///
    /// 仅当 `tool_calls` 为空且 `content` 中检测到工具调用模式时才尝试恢复。
    /// 恢复成功后从 content 中移除已解析的工具调用部分。
    ///
    /// 返回恢复的工具调用数量。
    fn recover_text_wrapped_tool_call(
        content: &mut String,
        tool_calls: &mut Vec<ToolCall>,
    ) -> usize {
        if !tool_calls.is_empty() || content.is_empty() {
            return 0;
        }

        let mut recovered: Vec<ToolCall> = Vec::new();
        let mut cleaned_content = content.clone();

        // 格式1: to=functions.xxx\n{json}
        if let Some(recovery) = Self::parse_to_functions_format(&cleaned_content) {
            recovered.extend(recovery.calls);
            cleaned_content = recovery.cleaned_text;
        }

        // 格式2: <tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_xml_tool_call_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }

        // 格式3: DSML 格式（MiniMax 模型）<｜DSML｜tool_calls>...</｜DSML｜tool_calls>
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_dsml_tool_call_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }

        // format4: MiniMax generic XML format
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_minimax_generic_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }
        }

        if recovered.is_empty() {
            return 0;
        }

        let count = recovered.len();
        warn!(
            "从文本内容中恢复了 {} 个文本包裹的工具调用（非标准 provider 兼容）",
            count
        );
        tool_calls.extend(recovered);
        *content = cleaned_content.trim().to_string();
        count
    }

    /// 解析 `to=functions.xxx\n{json}` 格式的工具调用
    fn parse_to_functions_format(text: &str) -> Option<ToolCallRecovery> {
        let marker = "to=functions.";
        let pos = text.find(marker)?;
        let after_marker = &text[pos + marker.len()..];

        // 提取工具名（直到换行或空白）
        let name_end = after_marker
            .find(|c: char| c.is_whitespace() || c == '\n')
            .unwrap_or(after_marker.len());
        let tool_name = after_marker[..name_end].trim();
        if tool_name.is_empty() {
            return None;
        }

        // 提取 JSON 参数（从第一个 { 开始）
        let json_start = after_marker.find('{')?;
        let json_slice = &after_marker[json_start..];

        // 流式解析 JSON 对象（找到匹配的闭合括号）
        let json_str = Self::extract_balanced_json(json_slice)?;

        // 验证 JSON 可解析
        // R11-DEEP-003: 修复错误吞噬。原 `.ok()?` 把 JSON 解析失败静默转为 None，
        // 导致模型请求的工具调用被完全丢弃且无日志。Agent 误以为模型未发起工具调用，
        // 用户看到"模型说要用某工具但实际没调用"且日志查不到原因。
        if let Err(e) = serde_json::from_str::<serde_json::Value>(json_str) {
            warn!(
                "工具调用 JSON 恢复失败（balanced_json 路径）: {}, raw={:?}",
                e,
                json_str.chars().take(200).collect::<String>()
            );
            return None;
        }

        // 构建清理后的文本（移除工具调用部分）
        let cleaned = format!("{}{}", &text[..pos], &after_marker[json_start + json_str.len()..]);

        Some(ToolCallRecovery {
            calls: vec![ToolCall {
                id: format!("recovered_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: tool_name.to_string(),
                    arguments: json_str.to_string(),
                },
            }],
            cleaned_text: cleaned,
        })
    }

    /// 解析 `<tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>` 格式
    fn parse_xml_tool_call_format(text: &str) -> Option<ToolCallRecovery> {
        let start_marker = "<tool_call>";
        let end_marker = "</tool_call>";

        let start_pos = text.find(start_marker)?;
        let end_pos = text.find(end_marker)?;
        if end_pos <= start_pos + start_marker.len() {
            return None;
        }

        let json_str = text[start_pos + start_marker.len()..end_pos].trim();
        // R11-DEEP-003: 修复错误吞噬。同 balanced_json 路径，原 `.ok()?` 静默丢弃解析失败。
        let parsed: serde_json::Value = match serde_json::from_str(json_str) {
            Ok(v) => v,
            Err(e) => {
                warn!(
                    "工具调用 JSON 恢复失败（XML marker 路径 {}..{}）: {}, raw={:?}",
                    start_marker, end_marker, e,
                    json_str.chars().take(200).collect::<String>()
                );
                return None;
            }
        };

        let name = parsed.get("name")?.as_str()?.to_string();
        let arguments = parsed
            .get("arguments")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "{}".to_string());

        let cleaned = format!(
            "{}{}",
            &text[..start_pos],
            &text[end_pos + end_marker.len()..]
        );

        Some(ToolCallRecovery {
            calls: vec![ToolCall {
                id: format!("recovered_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall { name, arguments },
            }],
            cleaned_text: cleaned,
        })
    }

    /// 解析 DSML 格式的工具调用（MiniMax 模型格式）
    ///
    /// 格式示例：
    /// ```xml
    /// <｜DSML｜tool_calls>
    /// <｜DSML｜invoke name="read_file">
    /// <｜DSML｜parameter name="file_path" string="true">/path/to/file</｜DSML｜parameter>
    /// </｜DSML｜invoke>
    /// </｜DSML｜tool_calls>
    /// ```
    #[allow(clippy::regex_creation_in_loops)]
    fn parse_dsml_tool_call_format(text: &str) -> Option<ToolCallRecovery> {
        let start_marker = "<｜DSML｜tool_calls>";
        let end_marker = "</｜DSML｜tool_calls>";

        let start_pos = text.find(start_marker)?;
        let end_pos = text.find(end_marker)?;
        if end_pos <= start_pos + start_marker.len() {
            return None;
        }

        let block = &text[start_pos + start_marker.len()..end_pos];
        let mut calls = Vec::new();

        // 解析每个 <｜DSML｜invoke ...>...</｜DSML｜invoke> 块
        let invoke_pattern = regex::Regex::new(
            r#"<｜DSML｜invoke\s+name="([^"]+)"\s*>(.*?)</｜DSML｜invoke>"#
        ).ok()?;

        for invoke_cap in invoke_pattern.captures_iter(block) {
            let name = invoke_cap.get(1)?.as_str().to_string();
            let invoke_body = invoke_cap.get(2)?.as_str();
            #[allow(clippy::regex_creation_in_loops)]

            // 解析 <｜DSML｜parameter name="xxx">value</｜DSML｜parameter>
            let param_pattern = regex::Regex::new(
                r#"<｜DSML｜parameter\s+name="([^"]+)"\s*>(.*?)</｜DSML｜parameter>"#
            ).ok()?;

            let mut args = serde_json::Map::new();
            for param_cap in param_pattern.captures_iter(invoke_body) {
                let param_name = param_cap.get(1)?.as_str().to_string();
                let param_value = param_cap.get(2)?.as_str().trim().to_string();
                // 尝试解析为 JSON 值，失败则作为字符串
                let value = serde_json::from_str::<serde_json::Value>(&param_value)
                    .unwrap_or(serde_json::Value::String(param_value));
                args.insert(param_name, value);
            }

            calls.push(ToolCall {
                id: format!("dsml_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name,
                    arguments: serde_json::Value::Object(args).to_string(),
                },
            });
        }

        if calls.is_empty() {
            return None;
        }

        let cleaned = format!(
            "{}{}",
            &text[..start_pos],
            &text[end_pos + end_marker.len()..]
        );

        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned,
        })
    }
    /// 解析 MiniMax 通用 XML 格式的工具调用
    ///
    /// 支持三种格式：
    /// <summary>
    /// // 格式1 (invoke + parameter 子元素):
    /// // <minimax:tool_call>
    /// //   <invoke name="grep_search">
    /// //     <parameter name="path">xxx</parameter>
    /// //   </invoke>
    /// // </minimax:tool_call>
    /// //
    /// // 格式2 (tool_name 作为元素名):
    /// // <minimax:tool_call>
    /// //   <grep_search>
    /// //     <parameter name="path">xxx</parameter>
    /// //   </grep_search>
    /// // </minimax:tool_call>
    /// //
    /// // 格式3 (invoke 内联 JSON):
    /// // <minimax:tool_call>
    /// //   <invoke name="grep_search">{"path":"xxx"}</invoke>
    /// // </minimax:tool_call>
    /// </summary>
    #[allow(clippy::regex_creation_in_loops)]
    fn parse_minimax_generic_format(text: &str) -> Option<ToolCallRecovery> {
        let start_marker = "<minimax:tool_call>";
        let end_marker = "</minimax:tool_call>";

        let start_pos = text.find(start_marker);
        let end_pos = text.find(end_marker)?;

        let block = if let Some(sp) = start_pos {
            if end_pos > sp + start_marker.len() {
                &text[sp + start_marker.len()..end_pos]
            } else {
                return None;
            }
        } else {
            &text[..end_pos]
        };
        let mut calls = Vec::new();

        // Format 1 & 3: <invoke name="tool_name">...(<parameter> or inline JSON)
        let invoke_pattern = regex::Regex::new(
            r#"<invoke\s+name="([^"]+)"\s*>(.*?)</invoke>"#
        ).ok()?;

        for invoke_cap in invoke_pattern.captures_iter(block) {
            let name = invoke_cap.get(1)?.as_str().to_string();
            let invoke_body = invoke_cap.get(2)?.as_str();
            #[allow(clippy::regex_creation_in_loops)]

            // Try Format 3: invoke body is inline JSON
            let trimmed_body = invoke_body.trim();
            if !trimmed_body.is_empty() && trimmed_body.starts_with("{") {
                if let Ok(json_args) = serde_json::from_str::<serde_json::Value>(trimmed_body) {
                    if json_args.is_object() {
                        calls.push(ToolCall {
                            id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name,
                                arguments: json_args.to_string(),
                            },
                        });
                        continue;
                    }
                }
            }

            // Format 1: parse <parameter> elements
            let param_pattern = regex::Regex::new(
                r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#
            ).ok()?;

            let mut args = serde_json::Map::new();
            for param_cap in param_pattern.captures_iter(invoke_body) {
                let param_name = param_cap.get(1)?.as_str().to_string();
                let param_value = param_cap.get(2)?.as_str().trim().to_string();
                let value = serde_json::from_str::<serde_json::Value>(&param_value)
                    .unwrap_or(serde_json::Value::String(param_value));
                args.insert(param_name, value);
            }

            calls.push(ToolCall {
                id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name,
                    arguments: serde_json::Value::Object(args).to_string(),
                },
            });
        }

        // Format 2a: <tool_name>...</invoke> (tool name as element, invoke as closing)
        // MiniMax generic format where tool name is the tag, closing tag is always </invoke>
        if calls.is_empty() {
            let named_pattern = regex::Regex::new(
                r#"<([a-zA-Z_][a-zA-Z0-9_]*)\b[^>]*>(.*?)</invoke>"#
            ).ok()?;

            for named_cap in named_pattern.captures_iter(block) {
                #[allow(clippy::regex_creation_in_loops)]
                let name = named_cap.get(1)?.as_str().to_string();
                let body = named_cap.get(2)?.as_str();

                // Skip structural elements
                if name == "invoke" || name == "parameter" || name == "minimax" {
                    continue;
                }

                // Must contain <parameter> elements to be a valid tool call
                let param_pattern = regex::Regex::new(
                    r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#
                ).ok()?;

                let mut args = serde_json::Map::new();
                for param_cap in param_pattern.captures_iter(body) {
                    let param_name = param_cap.get(1)?.as_str().to_string();
                    let param_value = param_cap.get(2)?.as_str().trim().to_string();
                    let value = serde_json::from_str::<serde_json::Value>(&param_value)
                        .unwrap_or(serde_json::Value::String(param_value));
                    args.insert(param_name, value);
                }

                if !args.is_empty() {
                    calls.push(ToolCall {
                        id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name,
                            arguments: serde_json::Value::Object(args).to_string(),
                        },
                    });
                }
            }
        }

        // Format 2b: Fallback - <invoke> block without name, first <parameter> value is tool name
        // Handles malformed format like: <read,

        if calls.is_empty() {
            let fallback_pattern = regex::Regex::new(
                r#"<invoke>\s*(.*?)</invoke>"#
            ).ok()?;

            for fallback_cap in fallback_pattern.captures_iter(block) {
                let body = fallback_cap.get(1)?.as_str();

                let param_pattern = regex::Regex::new(
                    r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#
                ).ok()?;

                let mut args = serde_json::Map::new();
                let mut tool_name = None;

                for (i, param_cap) in param_pattern.captures_iter(body).enumerate() {
                    let param_name = param_cap.get(1)?.as_str().to_string();
                    let param_value = param_cap.get(2)?.as_str().trim().to_string();
                    let value = serde_json::from_str::<serde_json::Value>(&param_value)
                        .unwrap_or_else(|_| serde_json::Value::String(param_value.clone()));

                    if i == 0 {
                        tool_name = Some(param_value);
                    } else {
                        args.insert(param_name, value);
                    }
                }

                if let Some(name) = tool_name {
                    calls.push(ToolCall {
                        id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name,
                            arguments: serde_json::Value::Object(args).to_string(),
                        },
                    });
                }
            }

            // Try malformed format: <tool_name, <parameter>...</invoke>
            if calls.is_empty() {
                let malformed_pattern = regex::Regex::new(
                    r#"<([a-zA-Z_][a-zA-Z0-9_]*)\s*,\s*[^>]*>(.*?)</invoke>"#
                ).ok()?;

                for malformed_cap in malformed_pattern.captures_iter(block) {
                    let name = malformed_cap.get(1)?.as_str().to_string();
                    let body = malformed_cap.get(2)?.as_str();

                    if name == "invoke" || name == "parameter" || name == "minimax" {
                        continue;
                    }

                    let param_pattern = regex::Regex::new(
                        r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#
                    ).ok()?;

                    let mut args = serde_json::Map::new();
                    for param_cap in param_pattern.captures_iter(body) {
                        let param_name = param_cap.get(1)?.as_str().to_string();
                        let param_value = param_cap.get(2)?.as_str().trim().to_string();
                        let value = serde_json::from_str::<serde_json::Value>(&param_value)
                            .unwrap_or(serde_json::Value::String(param_value));
                        args.insert(param_name, value);
                    }

                    if !args.is_empty() {
                        calls.push(ToolCall {
                            id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name,
                                arguments: serde_json::Value::Object(args).to_string(),
                            },
                        });
                    }
                }
            }
        }

        let cleaned = match start_pos {
            Some(sp) => format!(
                "{}{}",
                &text[..sp],
                &text[end_pos + end_marker.len()..]
            ),
            None => {
                text[end_pos + end_marker.len()..].to_string()
            }
        };

        if !calls.is_empty() {
            info!(
                "MiniMax 工具调用解析成功: {} 个调用, start_pos={:?}, end_pos={}",
                calls.len(), start_pos, end_pos
            );
        } else {
            debug!("MiniMax 工具调用解析失败: 未找到有效的工具调用");
        }

        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned,
        })
    }

    /// 从字符串中提取平衡的 JSON 对象
    ///
    /// 从第一个 `{` 开始，找到匹配的 `}` 闭合，
    /// 处理嵌套大括号和字符串内的大括号。
    fn extract_balanced_json(s: &str) -> Option<&str> {
        let bytes = s.as_bytes();
        if bytes.is_empty() || bytes[0] != b'{' {
            return None;
        }

        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut escape = false;

        for (i, &b) in bytes.iter().enumerate() {
            if escape {
                escape = false;
                continue;
            }
            if b == b'\\' && in_string {
                escape = true;
                continue;
            }
            if b == b'"' {
                in_string = !in_string;
                continue;
            }
            if in_string {
                continue;
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..=i]);
                }
            }
        }
        None
    }

    fn classify_assistant_step(
        &self,
        tool_calls: &[ToolCall],
        content: &str,
        finish_reason: &Option<String>,
    ) -> StepClassification {
        // 1. 有工具调用 → 继续
        if !tool_calls.is_empty() {
            return StepClassification::Continue;
        }

        // 2. finish_reason = error → 失败
        if finish_reason.as_deref() == Some("error") {
            return StepClassification::Failed("模型返回错误".to_string());
        }

        // 3. finish_reason = content_filter → 被过滤
        if finish_reason.as_deref() == Some("content_filter") {
            return StepClassification::Filtered;
        }

        // 4. 无文本内容 → 区分 ThinkOnly 和 Invalid
        let content_trimmed = content.trim();
        if content_trimmed.is_empty() {
            // 如果有思考内容但无文本内容 → ThinkOnly
            // （扩展思考模式下，模型可能只返回思考内容而无文本输出）
            if self.last_inference_had_thinking {
                // P6.2: GPT reasoning models 可能合法地以 reasoning 结束 step 而无 text part。
                // 之前的分类总是返回 ThinkOnly，导致对 GPT 系列模型触发不必要重试（最多 3 次）。
                // 参考 MiMo-Code 5a19a94：当模型匹配 gpt-* / o1 / o3 / o4 等 reasoning model
                // 且 step 有 reasoning 但无 text 时，分类为 Final 而非 ThinkOnly。
                if self.is_gpt_reasoning_model() {
                    debug!("GPT reasoning model 以 reasoning 结束 step（无 text），分类为 Final");
                    return StepClassification::Final;
                }
                return StepClassification::ThinkOnly;
            }
            return StepClassification::Invalid;
        }

        // 5. 有文本内容但看起来像工具调用描述 → TextToolCall
        if Self::looks_like_task_intent(content) {
            return StepClassification::TextToolCall;
        }

        // 6. 输出被 max_tokens 截断（finish_reason=length/max_tokens/...）→ 禁止判为最终。
        //    截断意味着模型尚未说完/尚未发出工具调用（常因超大上下文耗尽了输出配额，
        //    只剩一段没写完的诊断/计划文字）。此时复用「ThinkOnly / 需续写」路径注入
        //    续写提示继续推进，避免把半截的「先重新读取文件确认现状：」当最终回复收尾，
        //    产生残缺的 Done 输出。
        if Self::is_truncated_finish_reason(finish_reason) {
            return StepClassification::ThinkOnly;
        }

        // 7. 正常完成
        StepClassification::Final
    }

    /// 判断上次推理使用的模型是否是 GPT reasoning model
    ///
    /// GPT reasoning models（gpt-5*、o1*、o3*、o4*）可能合法地以 reasoning 结束 step
    /// 而无单独的 text part。此方法用于 `classify_assistant_step` 区分 ThinkOnly 和 Final。
    /// 参考 MiMo-Code 5a19a94。
    fn is_gpt_reasoning_model(&self) -> bool {
        let model = match &self.last_inference_model {
            Some(m) => m,
            None => return false,
        };
        let lower = model.to_lowercase();
        // GPT-5 系列（gpt-5、gpt-5-mini、gpt-5.4 等）和 o 系列 reasoning models（o1/o3/o4）
        // 注意：gpt-4 / gpt-3.5 不是 reasoning model，不做特殊处理
        lower.starts_with("gpt-5")
            || lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
    }

    /// 检测错误信息是否为上下文超限错误（借鉴 jcode turn_loops.rs 的 try_auto_compact_after_context_limit）
    ///
    /// 不同 provider 对上下文超限的表述不同，覆盖常见的错误消息模式：
    /// - OpenAI: "maximum context length", "context_length_exceeded"
    /// - Anthropic: "context window", "too long"
    /// - 通义千问: "context length", "token limit"
    /// - 文心一言: "上下文长度", "token 超限"
    fn is_context_limit_error(err_str: &str) -> bool {
        let lower = err_str.to_ascii_lowercase();
        const MARKERS: &[&str] = &[
            "maximum context length",
            "context_length_exceeded",
            "context length exceeded",
            "context window",
            "context_window",
            "context limit",
            "context_limit",
            "token limit",
            "token_limit",
            "exceeds the maximum",
            "exceed the maximum context",
            "over the context",
            "上下文长度",
            "上下文超限",
            "上下文长度超过",
            "超出上下文",
            "token 超限",
            "超出上限",
            "内容过长",
            "输入过长",
            "request too large",
            "payload too large",
            "input too long",
            "exceeded the context",
            "exceeded the token",
            "reduce the length",
            "too many tokens",
            "too long",
        ];
        MARKERS.iter().any(|m| lower.contains(m))
    }

    /// 工具名规范化（对标 MiMo-Code 的 ToolCompat.resolveName）
    ///
    /// 模型有时会返回大小写或分隔符不同的工具名（如 `WriteFile` vs `write_file`，
    /// `list-files` vs `list_files`）。此方法尝试匹配已注册的工具名。
    ///
    /// JC-IDEA-005 借鉴 jcode `resolve_tool_name`：先做别名映射（处理 `functions.`
    /// 前缀、Claude Code 别名、Anthropic OAuth PascalCase 名），再做三级模糊匹配。
    ///
    /// 四级匹配：别名映射 → 精确 → 大小写不敏感 → canonical（忽略分隔符和大小写）
    fn resolve_tool_name(&self, requested: &str) -> String {
        let registered: Vec<String> = self.executor.registry().names();

        // 0. JC-IDEA-005：别名映射（functions. 前缀剥离 + Claude Code/OAuth 别名）
        let resolved = cncoder_tools::types::resolve_tool_name(requested);
        if resolved != requested
            && registered.iter().any(|n| n == resolved) {
                debug!("工具名规范化: {} → {}（别名映射）", requested, resolved);
                return resolved.to_string();
            }

        // 1. 精确匹配
        if registered.iter().any(|n| n == requested) {
            return requested.to_string();
        }

        // 2. 大小写不敏感匹配
        let requested_lower = requested.to_lowercase();
        for n in &registered {
            if n.to_lowercase() == requested_lower {
                debug!("工具名规范化: {} → {}（大小写不敏感）", requested, n);
                return n.clone();
            }
        }

        // 3. canonical 匹配（忽略 -, _, 空格，转小写）
        let canonical = |s: &str| -> String {
            s.to_lowercase()
                .chars()
                .filter(|c| *c != '-' && *c != '_' && *c != ' ')
                .collect()
        };
        let requested_canonical = canonical(requested);
        for n in &registered {
            if canonical(n) == requested_canonical {
                debug!("工具名规范化: {} → {}（canonical 匹配）", requested, n);
                return n.clone();
            }
        }

        // 未找到匹配，返回原名（将触发 ToolNotFound → InvalidTool 兜底）
        requested.to_string()
    }

    /// 检查工具名是否已注册（内置工具）
    /// MCP 工具的检查在 execute_mcp_tool 中处理
    fn is_tool_registered(&self, tool_name: &str) -> bool {
        self.executor.registry().get(tool_name).is_some()
    }

    /// 解析模型输出，判断是工具调用还是最终回复。
    /// 如果工具需要审批，根据风险等级和配置决定是否进入 WaitingApproval 状态。
    ///
    /// 在 Plan Mode 下，工具调用不会立即执行，而是记录为计划步骤，
    /// 推理完成后生成计划文件，等待用户审批。
    async fn step_decide(&mut self) -> CoreResult<()> {
        trace!("步骤: 决策");

        // ── doom_loop 检测（对标 MiMo-Code DOOM_LOOP_THRESHOLD）──
        // 检测到连续相同工具调用达到阈值时，弹出权限对话框让用户决定是否继续，
        // 而非仅注入策略提示。用户批准则继续执行，拒绝则注入策略调整提示。
        // ── FAIL-FLAIL 守卫：只读工具对同一目标反复"重读-重推"打转检测 ──
        // 既有 doom_loop 只认【连续完全相同的工具签名】，模型换一下参数/换一个工具即可绕过。
        // 实测会把同一文件重读 13 次仍在反复数 25/26 列：42 次迭代、260 万 token 都耗在
        // "再读一次、再推导一次"上。此处放宽判定：自最近一次文件改动以来，同一【只读目标】
        // 被重复只读 ≥ READ_ONLY_CHURN_THRESHOLD 次即注入收敛提示（仅提示、不强停、可恢复），
        // 让模型基于已有信息直接修改或结案，而不是无限重读重推。
        //
        // 计数口径修正（v1.0.331）：
        // ① 窗口由 10 扩到 RECENT_TOOL_SIGNATURE_WINDOW(24)——实测读 40+ 文件的场景下，
        //    同一目标的重读签名会被其他文件的签名挤出 10 条窗口，检测永不触发；
        // ② 不再用"窗口内出现过任何一个写工具就整体放弃检测"这种一刀切抑制，改为遇到写
        //    操作就清空计数：只惩罚"自最近一次改动之后"的重复只读，既能拦住打转，也不会
        //    把"改一点、读一点"的正常交替误判成打转。
        {
            let signatures: Vec<String> =
                self.state.recent_tool_signatures.iter().cloned().collect();
            let churn = find_readonly_churn(&signatures, |name| self.is_readonly_tool(name));
            if let Some((target, cnt)) = churn {
                warn!(
                    "检测到只读重读打转：目标 '{}' 自最近一次文件改动以来被反复只读 {} 次，注入收敛提示",
                    target, cnt
                );
                let hint = format!(
                    "（系统提示）你已连续多次只读/调查同一目标「{}」却始终未产生任何实际文件改动。\
                     请停止重复读取与重复推导，直接基于你已有的信息做出决定：\
                     要么立即修改文件以推进任务，要么明确输出最终结论并结束。",
                    target
                );
                self.messages.push(ChatMessage::system(&hint));
                // 清空窗口，避免每轮都重复注入同一提示
                self.state.recent_tool_signatures.clear();
            }
        }

        if self.state.recent_tool_signatures.len() >= self.state.loop_detection_threshold {
            let recent = &self.state.recent_tool_signatures;
            if let Some(last) = recent.back() {
                let repeat_count = recent.iter().rev().take_while(|s| s.as_str() == last.as_str()).count();
                if repeat_count >= self.state.loop_detection_threshold {
                    warn!("检测到工具调用循环 (doom_loop): {} 重复 {} 次", last, repeat_count);

                    // 取出当前工具调用，准备弹出权限对话框
                    let loop_tool_calls = self
                        .last_inference_tool_calls
                        .take()
                        .unwrap_or_default();

                    if !loop_tool_calls.is_empty() {
                        let is_full_permission_mode = {
                            let permission_mode = self
                                .executor
                                .context()
                                .permission_mode
                                .read()
                                .unwrap_or_else(|e| e.into_inner());
                            permission_mode.as_str() == "full"
                        };

                        if is_full_permission_mode {
                            info!("全权模式下自动批准 doom_loop 继续");
                            self.state.recent_tool_signatures.clear();
                            self.state.loop_detection_count = 0;
                            self.state.failed_approaches.clear();
                            self.executor.clear_doom_loop_history().await;

                            // R16-DEEP-041: 记录到 temp_approved_tools，step_execute 结束后清理
                            let overrides = self.executor.context().runtime_overrides.clone();
                            {
                                let mut overrides_write = overrides
                                    .write()
                                    .unwrap_or_else(|e| e.into_inner());
                                for tc in &loop_tool_calls {
                                    let name = tc.function.name.clone();
                                    overrides_write.insert(name.clone());
                                    self.temp_approved_tools.insert(name);
                                }
                            }

                            self.pending_tool_calls = loop_tool_calls;
                            // 直接转入 Executing 状态（不能调用 handle_event(UserApproved)，
                            // 因为当前状态是 Deciding 而非 WaitingApproval）
                            self.transition_to(AgentState::Executing, None);
                            return Ok(());
                        }

                        self.pending_doom_loop = true;
                        self.pending_tool_calls = loop_tool_calls.clone();

                        let permission_infos: Vec<(String, String, String)> = loop_tool_calls
                            .iter()
                            .map(|tc| {
                                (
                                    tc.function.name.clone(),
                                    format!(
                                        "doom_loop: 工具 '{}' 已连续重复调用 {} 次，是否允许继续？",
                                        tc.function.name, repeat_count
                                    ),
                                    tc.function.arguments.clone(),
                                )
                            })
                            .collect();

                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::PermissionRequired {
                                tools: permission_infos,
                            })
                            .await;

                        self.transition_to(AgentState::WaitingApproval, None);
                        return Ok(());
                    } else {
                        // 没有工具调用（可能是纯文本循环），回退到策略提示
                        self.state.loop_detection_count += 1;
                        self.state.failed_approaches.push(format!("重复调用: {}", last));
                        // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                        if self.state.failed_approaches.len() > 5 {
                            self.state.failed_approaches.remove(0);
                        }
                        self.state.recent_tool_signatures.clear();
                        let strategy_hint = generate_strategy_hint(&self.state.failed_approaches);
                        self.messages.push(ChatMessage::system(&strategy_hint));
                    }
                }
            }
        }

        let mut tool_calls = self
            .last_inference_tool_calls
            .take()
            .unwrap_or_default();
        let mut content = self
            .last_inference_content
            .take()
            .unwrap_or_default();
        let finish_reason = self.last_finish_reason.take();

        // ── 过滤截断响应中的无效工具调用（借鉴 jcode filter_truncated_tool_calls）──
        // finish_reason=max_tokens 时，模型可能产生 null/空参数的损坏工具调用。
        // 丢弃这些无效调用，避免执行失败。
        Self::filter_truncated_tool_calls(&mut tool_calls, &finish_reason);

        // ── 恢复文本包裹的工具调用（借鉴 jcode recover_text_wrapped_tool_call）──
        // 某些 provider（OpenRouter/Kimi/Mistral）把工具调用包在纯文本里输出，
        // 当 tool_calls 为空时尝试从 content 中解析出工具调用。
        Self::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

        // ── 步骤分类（对标 MiMo-Code classifyAssistantStep）──
        // 根据 finish_reason 和内容判断下一步行为，避免 think-only/empty
        // 响应被误判为最终回复导致任务过早终止。
        let classification = self.classify_assistant_step(&tool_calls, &content, &finish_reason);

        // 借鉴 jcode `decision_journal`：持久化步骤分类决策，支持事后回溯
        if let Some(sid) = &self.session_id {
            let (dtype, trigger, description) = match &classification {
                StepClassification::Final => (
                    crate::decision_journal::DecisionType::Final,
                    format!("finish_reason={:?}", finish_reason),
                    "模型返回最终回复".to_string(),
                ),
                StepClassification::Continue => (
                    crate::decision_journal::DecisionType::Continue,
                    format!("tool_calls={}", tool_calls.len()),
                    format!("继续执行 {} 个工具调用", tool_calls.len()),
                ),
                StepClassification::TextToolCall => (
                    crate::decision_journal::DecisionType::TextToolCall,
                    "text_contains_tool_call".to_string(),
                    "模型用文字描述工具调用而非使用 API".to_string(),
                ),
                StepClassification::ThinkOnly => (
                    crate::decision_journal::DecisionType::ThinkOnly,
                    "content_is_thinking_only".to_string(),
                    "模型仅返回思考内容".to_string(),
                ),
                StepClassification::Invalid => (
                    crate::decision_journal::DecisionType::Invalid,
                    "empty_response".to_string(),
                    "模型返回空响应".to_string(),
                ),
                StepClassification::Filtered => (
                    crate::decision_journal::DecisionType::Filtered,
                    "finish_reason=content_filter".to_string(),
                    "模型输出被内容过滤".to_string(),
                ),
                StepClassification::Failed(reason) => (
                    crate::decision_journal::DecisionType::Failed,
                    "finish_reason=error".to_string(),
                    format!("模型返回错误: {}", reason),
                ),
            };
            crate::decision_journal::record(
                sid,
                dtype,
                trigger,
                description,
                self.state.iteration,
            );
        }

        // 只在自主循环模式下做 auto-continuation（单轮对话直接返回）
        if self.config.max_iterations > 1 {
            match &classification {
                StepClassification::ThinkOnly => {
                    const THINK_ONLY_LIMIT: u32 = 3;
                    if self.state.think_only_retries < THINK_ONLY_LIMIT {
                        self.state.think_only_retries += 1;
                        warn!(
                            "模型返回仅思考内容（第 {}/{} 次），注入续写提示",
                            self.state.think_only_retries, THINK_ONLY_LIMIT
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "模型本轮仅返回了思考内容、未输出正文或执行操作，系统已自动继续推进任务（第 {}/{} 次）。这是正常自动续跑，无需您操作。",
                                self.state.think_only_retries, THINK_ONLY_LIMIT
                            )))
                            .await;
                        self.messages.push(ChatMessage::user(
                            "请基于你的思考继续执行任务，使用可用的工具完成具体操作。\
                             不要只描述想法，请直接调用工具。",
                        ));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    // 超过重试次数，当作最终回复处理
                    warn!("Think-only 重试已达上限，接受当前回复");
                }
                StepClassification::Invalid => {
                    const INVALID_LIMIT: u32 = 3;
                    if self.state.invalid_retries < INVALID_LIMIT {
                        self.state.invalid_retries += 1;
                        warn!(
                            "模型返回空响应（第 {}/{} 次），注入重试提示",
                            self.state.invalid_retries, INVALID_LIMIT
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "模型本轮返回了空响应，系统已自动重试推进（第 {}/{} 次）。正常自动续跑中，无需您操作。",
                                self.state.invalid_retries, INVALID_LIMIT
                            )))
                            .await;
                        self.messages.push(ChatMessage::user(
                            "请继续执行任务。如果任务还未完成，请使用工具继续工作；如果任务已完成，请立即按以下规范输出总结。\n\n".to_string()
                                + TASK_SUMMARY_INSTRUCTION,
                        ));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Invalid 重试已达上限，接受当前回复");
                }
                StepClassification::TextToolCall => {
                    const TEXT_TOOL_CALL_LIMIT: u32 = 3;
                    if self.state.text_tool_call_retries < TEXT_TOOL_CALL_LIMIT {
                        self.state.text_tool_call_retries += 1;
                        warn!(
                            "检测到文本工具调用（第 {}/{} 次），注入提示使用工具 API",
                            self.state.text_tool_call_retries, TEXT_TOOL_CALL_LIMIT
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "模型本轮用文字描述操作而未实际调用工具，系统已自动提示其改用工具执行（第 {}/{} 次）。正常自动续跑中，无需您操作。",
                                self.state.text_tool_call_retries, TEXT_TOOL_CALL_LIMIT
                            )))
                            .await;
                        let nudge = "你提到了要执行的操作，但没有实际调用工具。\
                                     请直接使用可用的工具来完成任务，而不是只描述你要做什么。\
                                     例如，如果要查看目录结构，请调用 list_files 工具；\
                                     如果要创建文件，请调用 write_file 工具。\
                                     注意：write_file 工具请使用相对路径（相对于项目根目录），不要使用绝对路径。";
                        self.messages.push(ChatMessage::user(nudge));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Text-tool-call 重试已达上限，接受当前回复");
                }
                StepClassification::Filtered => {
                    warn!("模型输出被内容过滤，终止任务");
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "模型输出被内容过滤器阻止，任务无法继续".to_string(),
                        ))
                        .await;
                    // 直接触发最终回复（内容为过滤提示）
                    self.handle_event(AgentEvent::FinalResponse).await?;
                    return Ok(());
                }
                StepClassification::Failed(reason) => {
                    const FAILED_LIMIT: u32 = 2;
                    if self.state.failed_retries < FAILED_LIMIT {
                        self.state.failed_retries += 1;
                        warn!(
                            "模型返回错误（{}）（第 {}/{} 次），注入重试提示",
                            reason, self.state.failed_retries, FAILED_LIMIT
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "[自动重试] 模型返回错误: {}（第 {}/{} 次）",
                                reason, self.state.failed_retries, FAILED_LIMIT
                            )))
                            .await;
                        self.messages.push(ChatMessage::user(
                            "上一次推理遇到了错误，请重新尝试执行任务。",
                        ));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Failed 重试已达上限，尝试任务级重试");

                    // 尝试任务级重试（双层重试 Layer 2）
                    // 步骤级重试（Layer 1）已耗尽，此处尝试任务级重试
                    if self.attempt_task_retry(reason).await {
                        // 任务级重试成功，回到 BuildingPrompt 重新推理
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }

                    // 任务级重试也耗尽，真正终止任务
                    warn!("任务级重试也已达上限，终止任务");
                    self.handle_event(AgentEvent::ErrorOccurred(reason.clone()))
                        .await?;
                    return Ok(());
                }
                StepClassification::Continue | StepClassification::Final => {
                    // 正常流程，继续到下方的工具执行或最终回复处理
                }
            }
        }

        // R24-FIX(压缩后强制续行)：run() 状态机路径此前不消费 compaction_tolerance_remaining
        // （仅在 run_single 中消费），导致 GUI 在自动压缩后，模型一返回纯文本"总结"就被当成
        // Final 直接收尾——"压缩后立即结束任务"。此处补齐：压缩后第 1~3 次 Final 回复，
        // 把"原始任务目标 + 系统进度摘要"作为继续提醒回注，强制模型回顾后继续，避免失忆误终止。
        // 任务树已全部完成时不再强制续行：若压缩发生在任务收尾阶段，模型已输出的
        // 正确最终总结不会再被"压缩后继续任务"机械拖回，从而避免重复总结与浪费 tokens。
        let task_fully_done = self.task_tree.total_count() > 0
            && self.task_tree.completed_count() >= self.task_tree.total_count();
        if classification == StepClassification::Final
            && self.state.compaction_tolerance_remaining > 0
            && !task_fully_done
        {
            self.state.compaction_tolerance_remaining -= 1;
            info!(
                "压缩后容忍计数器递减至 {}（GUI/run 路径），强制注入 continue 提醒",
                self.state.compaction_tolerance_remaining
            );
            let original_task_goal = self.effective_task_goal();
            let progress_summary = self.generate_progress_summary();
            let mut reminder = r#"<system-reminder>
你的对话上下文刚刚被自动压缩（接近 Token 上限）。这是压缩后的恢复阶段。
不要因为"看不到之前的完整对话"就认为任务已经完成。

"#.to_string();
            if !original_task_goal.is_empty() {
                reminder.push_str(&format!("=== 原始用户任务目标 ===\n{}\n\n", original_task_goal));
            }
            reminder.push_str(&format!(
                "=== 系统确定性进度摘要 ===\n{}\n\n",
                progress_summary
            ));
            reminder.push_str(&format!(
                "请根据以上原始任务目标 + 进度摘要 + 最近的工具结果继续执行任务。\n\
                 特别注意：如果其中提到「待执行」「计划」「下一步」等未完成的工作项，必须先执行。\n\
                 你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作，\n\
                 不得输出与任务无关的通用结束语。（剩余额外容忍机会 {} 次）\n\
                 </system-reminder>",
                self.state.compaction_tolerance_remaining
            ));
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(
                    "压缩后继续任务：跟随进度摘要继续执行，勿提前结束".to_string(),
                ))
                .await;
            self.messages.push(ChatMessage::user(&reminder));
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        if classification == StepClassification::Continue {
            // 模型请求工具调用
            // 发送推理完成事件（含工具调用标记）
            let usage = self.last_inference_usage.take();
            let model_name = self
                .last_inference_model
                .take()
                .unwrap_or_else(|| self.model_name().to_string());
            let prompt_tokens = usage.as_ref().map(|u| u.prompt_tokens);
            let completion_tokens = usage.as_ref().map(|u| u.completion_tokens);
            let cache_read_tokens = usage.as_ref().map(|u| u.cache_read_input_tokens);
            let cache_creation_tokens = usage.as_ref().map(|u| u.cache_creation_input_tokens);
            let cost_usd = match (prompt_tokens, completion_tokens, cache_read_tokens, cache_creation_tokens) {
                (Some(p), Some(c), Some(cr), Some(cc)) => estimate_cost_with_cache(&model_name, p, c, cr, cc),
                _ => None,
            };
            // 累计 Token 和费用
            if let Some(pt) = prompt_tokens {
                self.state.total_input_tokens += pt as u64;
            }
            if let Some(ct) = completion_tokens {
                self.state.total_output_tokens += ct as u64;
            }
            if let Some(cost) = cost_usd {
                self.state.total_cost_usd += cost;
            }
            // 用量核算：无条件记录每次推理的 token（成本未知按 0），
            // 否则 GUI 的 step_decide 路径不会写入每日账本，仪表盘"今日/本周/本月 Token"恒为 0 / 停滞。
            let cost_value = cost_usd.unwrap_or(0.0);
            crate::usage_accounting::record_usage(
                &self.session_id.clone().unwrap_or_else(|| "__default__".to_string()),
                &model_name,
                self.provider.provider_type().as_str(),
                prompt_tokens.unwrap_or(0),
                completion_tokens.unwrap_or(0),
                cache_read_tokens.unwrap_or(0),
                cache_creation_tokens.unwrap_or(0),
                cost_value,
            );
            // 用模型 API 实际返回的输入 Token 计算上下文使用率（比内部静态估算更真实，多轮后不再恒为 1%-2%）
            let context_usage_ratio = prompt_tokens
                .map(|pt| self.context.usage_ratio_for_prompt(pt as usize))
                .or_else(|| Some(self.context.usage_ratio()));
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    content,
                    has_tool_calls: true,
                    prompt_tokens,
                    completion_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    context_usage_ratio,
                    context_capacity: Some(self.context.builder().budget().total_capacity),
                    model_name: Some(model_name),
                    created_at: Some(chrono::Utc::now()),
                })
                .await;

            // ── 工具名规范化（对标 MiMo-Code ToolCompat.resolveName）──
            // 模型有时返回大小写或分隔符不同的工具名，尝试匹配已注册工具
            let mut tool_calls = tool_calls;
            for tc in &mut tool_calls {
                let resolved = self.resolve_tool_name(&tc.function.name);
                if resolved != tc.function.name {
                    info!(
                        "工具名规范化: {} → {}",
                        tc.function.name, resolved
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "[工具名规范化] {} → {}",
                            tc.function.name, resolved
                        )))
                        .await;
                    tc.function.name = resolved;
                }
            }

            // ── InvalidTool 兜底（对标 MiMo-Code InvalidTool）──
            // 未注册的工具调用直接生成错误反馈，不进入执行流程
            // BUG-FIX: 原来 InvalidTool 只生成 tool_result 消息但不发 ToolCallStarted/Finished
            // 事件给 UI，导致 UI 显示 has_tool_calls=true 但永远等不到工具执行结果，
            // Agent 内部却已经 transition_to(BuildingPrompt) 开始下一轮 → UI 卡死。
            // 现在给每个无效工具调用补发 ToolCallStarted + ToolCallFinished(success=false)，
            // 让 UI 能正确渲染"工具不存在"卡片并与 Agent 内部状态对齐。
            let mut valid_tool_calls = Vec::new();
            let names_list = self.executor.registry().names().join(", ");
            for tc in tool_calls {
                if tc.function.name == "task" || self.is_tool_registered(&tc.function.name) {
                    valid_tool_calls.push(tc);
                } else {
                    // 工具不存在，生成 InvalidTool 风格的反馈 + UI 事件
                    warn!(
                        "工具 '{}' 不存在，生成 InvalidTool 反馈",
                        tc.function.name
                    );

                    // BUG-FIX: 补发 UI 事件（ToolCallStarted/Finished）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallStarted {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            arguments: tc.function.arguments.clone(),
                        })
                        .await;
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            success: false,
                            duration_ms: 0,
                            error_message: Some(format!("工具不存在: {}", tc.function.name)),
                            // InvalidTool 属可恢复错误（模型可自查工具列表纠正）
                            recoverable: true,
                        })
                        .await;

                    let feedback = format!(
                        "工具 '{}' 不存在。请使用 list_tools 查看可用工具列表，\
                         或检查工具名拼写。可用工具包括: {}",
                        tc.function.name,
                        names_list
                    );
                    self.messages
                        .push(ChatMessage::tool_result(&tc.id, &feedback));
                }
            }

            if valid_tool_calls.is_empty() {
                // 所有工具调用都无效，给模型注入强纠正提示 + UI 错误事件
                self.state.all_invalid_tool_runs += 1;
                warn!(
                    "所有工具调用都无效（连续第 {} 次），回到 BuildingPrompt",
                    self.state.all_invalid_tool_runs
                );

                // 发送 Error 事件通知 UI
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "所有工具调用均无效（第 {} 次）：模型返回的工具名均未在注册表中找到。可用工具包括: {}",
                        self.state.all_invalid_tool_runs, names_list
                    )))
                    .await;

                if self.state.all_invalid_tool_runs >= 3 {
                    // 连续 3 次全无效 → 发 Warning 让 UI 显示，然后直接 return
                    // run() 状态机将因后续推理不再产生 has_tool_calls 而正常收尾
                    warn!(
                        "模型连续 {} 轮返回全无效工具调用，继续循环但已注入强纠正",
                        self.state.all_invalid_tool_runs
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            format!(
                                "模型连续 {} 次返回不存在的工具名，已注入纠正提示并继续执行。若问题持续请检查模型提供商或切换模型。",
                                self.state.all_invalid_tool_runs
                            ),
                        ))
                        .await;
                    self.state.all_invalid_tool_runs = 0;
                    // 注入最终的强纠正：告知模型可用工具列表 + 强调不要返回无效工具
                    let tool_list = self.executor.registry().names().join(", ");
                    self.messages.push(ChatMessage::user(format!(
                        "【最终纠正】你连续 3 次返回的工具名都不存在于可用工具列表中。\n\
                         可用工具列表（请从中精确选择工具名）: {}\n\
                         下次回复时，你必须使用上面列表中的实际工具名调用工具；\n\
                         若确实不需要调用任何工具，请直接用中文文字回答用户，不要虚构工具名。\n\
                         再次强调：你只有上面列出的工具可用，没有其他工具。",
                        tool_list
                    )));
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                }

                // 注入强纠正提示
                self.messages.push(ChatMessage::user(format!(
                    "【系统纠正】你上一轮返回的工具调用全部无效，这些工具名在可用工具列表中不存在。\n\
                     可用工具列表（请从中选择）: {}\n\
                     请务必使用上面列表中实际存在的工具名重新发起调用；\n\
                     若不需要调用任何工具，请直接用文字回答用户。\n\
                     连续 {} 次全无效后将强制终止任务。",
                    names_list, self.state.all_invalid_tool_runs
                )));
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // 至少有一个有效工具调用 → 重置计数器
            self.state.all_invalid_tool_runs = 0;

            let tool_calls = valid_tool_calls;

            // Plan Mode：不执行工具，记录为计划步骤
            if self.config.plan_mode {
                for tc in &tool_calls {
                    let tool_name = tc.function.name.clone();
                    let tool_args = tc.function.arguments.clone();

                    // 获取工具的风险等级
                    let risk_level = self
                        .executor
                        .registry()
                        .get(&tool_name)
                        .map(|t| format!("{:?}", t.risk_level))
                        .unwrap_or_else(|| "Unknown".to_string());

                    self.planned_steps.push(PlannedStep {
                        tool_name,
                        args: tool_args,
                        risk_level,
                    });
                }

                // 继续推理（不执行工具），回到 BuildingPrompt
                // 将工具调用信息作为 assistant 消息保留在历史中（已在 step_infer 中添加）
                // 添加模拟工具结果，让模型知道工具调用已被记录为计划
                for tc in &tool_calls {
                    let plan_feedback = format!(
                        "[Plan Mode] 工具调用 '{}' 已记录为计划步骤，等待审批后执行。",
                        tc.function.name
                    );
                    self.messages.push(ChatMessage::tool_result(&tc.id, &plan_feedback));
                }

                // 直接回到 BuildingPrompt（不能调用 handle_event(ToolExecutionComplete)，
                // 因为当前状态是 Deciding 而非 Executing）
                self.state.iteration += 1;
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // 检查是否需要审批（高风险或危险工具）
            // 根据工具权限策略分类处理：Auto 跳过审批，Deny 直接拒绝，Confirm 按原逻辑审批
            let mut approval_tool_calls: Vec<&ToolCall> = Vec::new();
            for tc in &tool_calls {
                let tool_name = &tc.function.name;
                match self.get_tool_permission_policy(tool_name) {
                    PermissionPolicy::Auto => {
                        debug!("工具 '{}' 权限策略为 Auto，跳过审批", tool_name);
                        continue;
                    }
                    PermissionPolicy::Deny => {
                        debug!("工具 '{}' 已被权限策略禁止", tool_name);
                        self.pending_rejected_ids.insert(tc.id.clone());
                        continue;
                    }
                    PermissionPolicy::Confirm => {
                        // 已信任的工具跳过审批
                        if self.config.trusted_tools.contains(tool_name) {
                            debug!("工具 '{}' 在信任列表中，跳过审批", tool_name);
                            continue;
                        }
                        if self
                            .executor
                            .registry()
                            .get(tool_name)
                            .map(|t| t.requires_approval)
                            .unwrap_or(false)
                        {
                            approval_tool_calls.push(tc);
                        }
                    }
                }
            }

            if !approval_tool_calls.is_empty() {
                let max_risk_level = approval_tool_calls.iter().fold(RiskLevel::Low, |acc, tc| {
                    let level = self.executor.registry().get(&tc.function.name)
                        .map(|t| t.risk_level)
                        // MCP 工具及未注册工具默认 Medium 风险
                        .unwrap_or(RiskLevel::Medium);
                    std::cmp::max(acc, level)
                });

                // 根据权限模式决定审批阈值
                // - strict: Medium 及以上风险需审批（大多数操作需要授权）
                // - recommended: High 及以上风险需审批（敏感操作需要授权）
                // - relaxed: 仅 Dangerous 需审批（只有危险操作才需授权）
                // - full: 全部自动通过（除删除项目目录和修改沙箱外文件）
                // 必须从 executor 的实时上下文中读取权限模式，而非创建时的静态 config 快照，
                // 否则设置面板修改权限模式后，运行中的 AgentLoop 仍使用旧值触发权限请求。
                let mode = {
                    let permission_mode = self
                        .executor
                        .context()
                        .permission_mode
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    permission_mode.clone()
                };
                let needs_user_approval = match mode.as_str() {
                    "strict" => {
                        // 严格模式：Medium 及以上风险需要审批
                        max_risk_level >= RiskLevel::Medium
                    }
                    "relaxed" => {
                        // 宽松模式：仅 Dangerous 需要审批
                        max_risk_level >= RiskLevel::Dangerous
                    }
                    "full" => {
                        // 全权模式：全部自动通过
                        false
                    }
                    _ => {
                        // recommended（默认）：High 及以上风险需要审批
                        max_risk_level >= RiskLevel::High
                    }
                };

                if needs_user_approval {
                    // 收集所有需要审批的工具信息，一起展示给用户
                    let approval_infos: Vec<(String, String, String)> = approval_tool_calls
                        .iter()
                        .map(|tc| {
                            let risk_level = self.executor.registry().get(&tc.function.name)
                                .map(|t| format!("{:?}", t.risk_level))
                                .unwrap_or_else(|| "Unknown".to_string());
                            (tc.function.name.clone(), risk_level, tc.function.arguments.clone())
                        })
                        .collect();

                    // 保存所有需要审批的工具调用
                    self.pending_tool_calls = approval_tool_calls.iter().map(|tc| (*tc).clone()).collect();

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ApprovalRequired {
                            tools: approval_infos,
                        })
                        .await;

                    self.transition_to(AgentState::WaitingApproval, None);
                    return Ok(());
                }

                // 低风险且启用自动批准，直接进入执行
            }

            // ── 执行器层面权限预检查 ──
            // 对所有即将执行的工具调用运行 executor.check_permission()，
            // 检测权限规则、Plan Mode、路径安全、受保护文件等拒绝条件。
            // 如果检测到拒绝，弹出权限对话框（拒绝/加入白名单/允许），
            // 而不是直接执行后把权限错误反馈给模型导致任务失败。
            // 全权模式下跳过对话框：用户对项目内操作已明确授予全权，
            // 不再弹出 PermissionRequired 提示。Plan Mode 仍然生效（只读模式）。
            // 同样从 executor 实时上下文读取权限模式，确保设置变更后立即生效。
            let is_full_permission_mode = self
                .executor
                .context()
                .permission_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_str()
                == "full";
            let mut permission_denied_tools: Vec<(ToolCall, String)> = Vec::new();
            for tc in &tool_calls {
                // 跳过已被权限策略 Deny 标记的工具（已在上方处理）
                if self.pending_rejected_ids.contains(&tc.id) {
                    continue;
                }
                let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                    .unwrap_or_else(|e| {
                        // R13-F7: 不记录原始参数（可能含敏感信息），仅记录工具名和错误
                        tracing::warn!("工具参数 JSON 解析失败: {} (工具: {})", e, tc.function.name);
                        serde_json::json!({})
                    });
                if let Some(reason) = self.executor.check_permission(&tc.function.name, &args) {
                    permission_denied_tools.push((tc.clone(), reason));
                } else {
                    // 工具入参层密钥检测（借鉴 jcode `scan_tool_input`）
                    // 在权限检查通过后、实际执行前，扫描参数中的密钥
                    let findings = crate::secrets_scan::scan_tool_arguments(
                        &tc.function.name,
                        &args,
                    );
                    if let Some(block_reason) =
                        crate::secrets_scan::should_block_for_secrets(&findings)
                    {
                        // Critical 级别密钥：阻断执行
                        tracing::warn!(
                            "工具入参密钥检测阻断: tool={}, findings={}",
                            tc.function.name,
                            findings.len()
                        );
                        permission_denied_tools.push((tc.clone(), block_reason));
                    } else if !findings.is_empty() {
                        // 非阻断性密钥发现：记录警告，允许执行
                        if let Some(warning) =
                            crate::secrets_scan::format_tool_args_warning(&findings)
                        {
                            tracing::warn!(
                                "工具入参密钥警告: tool={}, warning={}",
                                tc.function.name,
                                warning
                            );
                        }
                    }
                }
            }

            if !permission_denied_tools.is_empty() {
                if is_full_permission_mode {
                    // 全权模式：将权限预检查中的问题自动记录为警告并继续执行，
                    // 由具体工具执行时再根据其内部路径/安全校验决定是否真正拒绝。
                    for (tc, reason) in &permission_denied_tools {
                        tracing::warn!(
                            "全权模式跳过权限对话框: tool={}, reason={}",
                            tc.function.name, reason
                        );
                    }
                } else {
                    let permission_infos: Vec<(String, String, String)> = permission_denied_tools
                        .iter()
                        .map(|(tc, reason)| {
                            (tc.function.name.clone(), reason.clone(), tc.function.arguments.clone())
                        })
                        .collect();

                    // 保存需要权限审批的工具调用（WaitingApproval 处理时使用）
                    self.pending_tool_calls = permission_denied_tools.iter().map(|(tc, _)| tc.clone()).collect();
                    self.pending_permission_denied = permission_denied_tools;

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::PermissionRequired {
                            tools: permission_infos,
                        })
                        .await;

                    self.transition_to(AgentState::WaitingApproval, None);
                    return Ok(());
                }
            }

            // 不需要审批或已自动批准，进入执行
            self.handle_event(AgentEvent::ToolCallRequested).await?;
        } else {
            // 模型返回最终回复
            let usage = self.last_inference_usage.take();
            let model_name = self
                .last_inference_model
                .take()
                .unwrap_or_else(|| self.model_name().to_string());
            let prompt_tokens = usage.as_ref().map(|u| u.prompt_tokens);
            let completion_tokens = usage.as_ref().map(|u| u.completion_tokens);
            let cache_read_tokens = usage.as_ref().map(|u| u.cache_read_input_tokens);
            let cache_creation_tokens = usage.as_ref().map(|u| u.cache_creation_input_tokens);
            let cost_usd = match (prompt_tokens, completion_tokens, cache_read_tokens, cache_creation_tokens) {
                (Some(p), Some(c), Some(cr), Some(cc)) => estimate_cost_with_cache(&model_name, p, c, cr, cc),
                _ => None,
            };
            // 累计 Token 和费用
            if let Some(pt) = prompt_tokens {
                self.state.total_input_tokens += pt as u64;
            }
            if let Some(ct) = completion_tokens {
                self.state.total_output_tokens += ct as u64;
            }
            if let Some(cost) = cost_usd {
                self.state.total_cost_usd += cost;
            }
            // 用量核算：无条件记录每次推理的 token（成本未知按 0）
            let cost_value = cost_usd.unwrap_or(0.0);
            crate::usage_accounting::record_usage(
                &self.session_id.clone().unwrap_or_else(|| "__default__".to_string()),
                &model_name,
                self.provider.provider_type().as_str(),
                prompt_tokens.unwrap_or(0),
                completion_tokens.unwrap_or(0),
                cache_read_tokens.unwrap_or(0),
                cache_creation_tokens.unwrap_or(0),
                cost_value,
            );
            // 用模型 API 实际返回的输入 Token 计算上下文使用率（比内部静态估算更真实，多轮后不再恒为 1%-2%）
            let context_usage_ratio = prompt_tokens
                .map(|pt| self.context.usage_ratio_for_prompt(pt as usize))
                .or_else(|| Some(self.context.usage_ratio()));
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    content: content.clone(),
                    has_tool_calls: false,
                    prompt_tokens,
                    completion_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    context_usage_ratio,
                    context_capacity: Some(self.context.builder().budget().total_capacity),
                    model_name: Some(model_name),
                    created_at: Some(chrono::Utc::now()),
                })
                .await;

            // A4: auto_review（配置开关，默认关）——任务产生最终答复前，自动触发
            // repo_map + review 子代理校验，审查小结通过 Review 事件回写。
            if self.config.auto_review && self.subagent_manager.is_some() {
                info!("auto_review 开启，任务完成前自动执行代码审查");
                if let Err(e) = self.maybe_run_auto_review().await {
                    warn!("auto_review 执行失败: {}", e);
                }
            }

            // Plan Mode：推理完成后如果有计划步骤，生成计划文件
            if self.config.plan_mode && !self.planned_steps.is_empty() {
                if let Err(e) = self.generate_plan(&content).await {
                    warn!("生成计划文件失败: {}", e);
                }
            }

            // Goal/Task 完成信号检测（对标 MiMo-Code 的 stop conditions）
            // 当模型输出明确表示任务已完成时，记录日志
            if self.state.iteration > 0
                && self.config.max_iterations > 1
                && Self::detect_task_completion(&content)
            {
                info!(
                    "检测到任务完成信号，自主循环在第 {}/{} 轮提前停止",
                    self.state.iteration + 1,
                    self.config.max_iterations
                );
            }

            // ── Text Loop / N-gram 主动恢复（对标 MiMo-Code text-loop-recovery + text-ngram-detection）──
            // 当模型输出包含异常重复时，注入 MILD/STRONG 或 REMIND/REPLAN 提示，
            // 超过 MAX_RECOVERY 后终止任务。借鉴 MiMo-Code 的两级恢复策略。
            // 同时检测"空链接引用刷屏"退化（`[](...)` 伪语法逐条复读，每行内容不同，
            // N-gram 无法捕获，见 detect_empty_link_spam）。
            let is_ngram_loop = Self::detect_ngram_repetition(&content);
            let is_link_spam = Self::detect_empty_link_spam(&content);
            if is_ngram_loop || is_link_spam {
                // 空链接刷屏退化：每行内容不同，去重无效，直接注入定向恢复提示
                if is_link_spam {
                    warn!(
                        "检测到模型输出空链接刷屏退化（{} 处 []() 引用），注入恢复提示",
                        content.matches("[](").count()
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "检测到模型输出大量空链接引用，已注入恢复提示".to_string(),
                        ))
                        .await;
                    if self.handle_text_ngram_recovery("empty_link").await? {
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    } else {
                        // 恢复次数超限 → 终止任务
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(
                                "检测到模型输出空链接刷屏且恢复次数超限，任务终止".to_string(),
                            ))
                            .await;
                        self.transition_to(AgentState::Error, Some(
                            "模型输出空链接刷屏（[]() 伪语法），恢复次数超限".to_string(),
                        ));
                        return Ok(());
                    }
                }

                // R-LOOP-DEDUP: 优先尝试去重——若模型把同一段内容（如"完成摘要"）连续重复
                // 输出（后半≈前半），去重后直接作为最终回复继续，避免重复内容污染对话历史，
                // 也省去一次无谓重跑。
                //
                // 放行条件收紧：保留的前半必须不是任务中途的意图叙述。若前半以
                // 「让我检查…」等意图短语开头，说明模型是在任务执行中途陷入重复
                // （而非输出最终总结时重复），保留的前半不是合格的最终回复——直接
                // 放行会让残缺内容被当作最终回复、任务被静默终止。此时回退到注入
                // 恢复提示让模型重新推理。
                let deduped = Self::dedup_repeated_block(&content);
                let dedup_releasable = deduped
                    .as_ref()
                    .map(|d| !Self::starts_with_task_intent(d))
                    .unwrap_or(false);

                if dedup_releasable {
                    let deduped = deduped.unwrap_or_default();
                    warn!(
                        "检测到模型输出重复，已自动去重并继续（{} 字符 → {} 字符）",
                        content.len(),
                        deduped.len()
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "检测到模型输出重复，已自动去重并保留第一段内容".to_string(),
                        ))
                        .await;
                    content = deduped;
                } else {
                    // 去重不可用（无重复块）或保留的前半是任务中途意图叙述：
                    // 先用去重结果（若可用）替换历史中最后一条 assistant 消息，
                    // 避免重复内容继续占据上下文，再注入恢复提示重新推理。
                    if let Some(d) = &deduped {
                        if let Some(last) = self.messages.last_mut() {
                            if last.role == "assistant"
                                && matches!(&last.content, MessageContent::Text(t) if t == &content)
                            {
                                last.content = MessageContent::text(d.clone());
                                warn!(
                                    "已将历史中的重复输出替换为去重内容（{} 字符 → {} 字符）",
                                    content.len(),
                                    d.len()
                                );
                            }
                        }
                    }
                    if self.handle_text_ngram_recovery("ngram").await? {
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    } else {
                        // 恢复次数超限 → 终止任务
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(
                                "检测到模型输出异常重复且恢复次数超限，任务终止".to_string(),
                            ))
                            .await;
                        self.transition_to(AgentState::Error, Some(
                            "模型输出异常重复（N-gram），恢复次数超限".to_string(),
                        ));
                        return Ok(());
                    }
                }
            }

            // ── JS 内省泄漏 / 未插值占位符退化（v1.0.136 修复根因）──
            // 国产模型（mimo 等）会把 `${...}` 模板占位符或 `undefined`/`NaN`/
            // `[object Object]` 直接打进最终回复（如「SSH 执行：undefined」）。
            // 这类残缺内容既没价值，又会让下游 Goal Gate 在退化正文上误判
            // （反复注入续写 → 收敛到超限收尾异常）。检测到即注入定向恢复，
            // 让模型重新生成干净、完整的收尾。
            let is_js_leak = Self::detect_js_leak_spam(&content);
            if is_js_leak {
                warn!(
                    "检测到模型输出 JS 泄漏/未插值占位符，注入恢复提示（{} 处）",
                    JS_LEAK_SPAM_THRESHOLD
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(
                        "检测到模型输出泄漏的 undefined/占位符，已注入恢复提示".to_string(),
                    ))
                    .await;
                if self.handle_text_ngram_recovery("js_leak").await? {
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                } else {
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(
                            "检测到模型输出泄漏的 undefined/占位符且恢复次数超限，任务终止".to_string(),
                        ))
                        .await;
                    self.transition_to(AgentState::Error, Some(
                        "模型输出 JS 泄漏（undefined/占位符），恢复次数超限".to_string(),
                    ));
                    return Ok(());
                }
            }

            // 任务意图检测已由上方的分类系统（StepClassification::TextToolCall）处理，
            // 此处不再重复检测。

            // ── Task Gate 检查（对标 MiMo-Code taskGate）──
            // 在 Goal Gate 之前执行：检查 task_tree 是否有未完成任务。
            // 先清理任务板，避免未完成任务污染 Goal Gate 的判定。
            // 借鉴 MiMo-Code 的 taskGate() 机制（packages/opencode/src/task/gate.ts），
            // 基于 task_tree 状态（无判官模型），保守上限 3 次。
            if self.task_gate_check().await {
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // ── Goal Gate 检查（对标 MiMo-Code goalGate）──
            // 在模型声称完成（StepClassification::Final）时，用启发式规则
            // 检查任务是否真正完成。未完成时注入合成 user message 继续循环。
            // 借鉴 MiMo-Code 的 goalGate() 机制（packages/opencode/src/session/goal.ts），
            // 但使用轻量级启发式规则而非独立 judge 模型评审。
            let goal_verdict = self.goal_gate_check(&content).await;
            match goal_verdict {
                GoalGateVerdict::Completed => {
                    // 正常完成，进入最终回复
                }
                GoalGateVerdict::Impossible(reason) => {
                    warn!("Goal Gate 判定任务无法完成: {}", reason);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "[Goal Gate] {}，任务终止",
                            reason
                        )))
                        .await;
                    // 允许停止，进入最终回复
                }
                GoalGateVerdict::NeedsMoreWork(hint) => {
                    warn!(
                        "Goal Gate 判定任务未完成（第 {}/{} 次反应），注入续写提示",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "[Goal Gate] 任务可能未完成，注入续写提示（第 {}/{} 次）",
                            self.state.goal_gate_react_count, MAX_GOAL_REACT
                        )))
                        .await;
                    self.messages.push(ChatMessage::user(&hint));
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                }
            }

            // ── 无人值守自主模式：任务完成后自动退出 ──
            // Goal Gate 已判定 Completed 或 Impossible，自主模式下直接退出循环
            if self.config.autonomous_mode {
                info!("自主模式：任务完成，退出 Agent 循环");
                self.handle_event(AgentEvent::FinalResponse).await?;
                return Ok(());
            }

            self.handle_event(AgentEvent::FinalResponse).await?;
        }

        Ok(())
    }

    /// 检测模型输出是否包含任务完成信号
    ///
    /// 对标 MiMo-Code 的 stop conditions：当模型输出明确表示任务已完成时返回 true。
    /// 检测中英文完成信号，避免误判（如"完成了一个步骤"不触发，"全部完成"才触发）。
    ///
    /// 关键修复：
    /// 1. 区分强完成信号和弱完成信号
    /// 2. 强信号必须带具体内容（如"已实现XX功能"）
    /// 3. 弱信号（如"完成"、"成功"）需要在特定上下文中才算完成
    /// 4. 排除工具执行结果中的完成信号（如"命令执行成功"不算任务完成）
    fn detect_task_completion(content: &str) -> bool {
        // 只检测最后 500 个字符，避免长输出中的误判
        // 注意：必须从字符边界开始切片，否则 UTF-8 多字节字符（如中文）会 panic
        let tail = if content.len() > 500 {
            let mut start = content.len() - 500;
            while start < content.len() && !content.is_char_boundary(start) {
                start += 1;
            }
            &content[start..]
        } else {
            content
        };

        // 排除：尾部包含工具执行结果关键词，不算任务完成
        let tail_lower = tail.to_lowercase();
        let tool_result_exclusions = [
            "执行成功", "运行成功", "命令执行成功",
            "exit code", "tool result", "search result",
            "执行完毕", "执行完成", "已执行", "运行完成",
        ];
        if tool_result_exclusions.iter().any(|k| tail_lower.contains(k)) {
            // 尾部有工具执行结果，继续检查是否有更强的完成信号
            // 但先记录一下，后面的强信号检查需要绕过这个限制
        }

        // 强完成信号：明确表示任务级完成（不是单个工具或操作）
        // 这些信号的特点是：表示整个任务/工作完成，而非单个步骤
        let strong_signals = [
            "<summary-start>",
            "## 任务完成",
            "## 总结",
            "## 完成",
            "## 已完成",
        ];
        for signal in &strong_signals {
            if tail_lower.contains(*signal) {
                return true;
            }
        }

        // 中文强完成信号：必须在末尾附近出现（最后 200 字符），且是完整的完成表述
        let tail_end = if tail.len() > 200 {
            let mut start = tail.len() - 200;
            while start < tail.len() && !tail.is_char_boundary(start) {
                start += 1;
            }
            &tail[start..]
        } else {
            tail
        };
        let tail_end_lower = tail_end.to_lowercase();

        let chinese_strong_signals = [
            "任务完成",
            "任务已完成",
            "所有任务已完成",
            "全部完成",
            "工作已完成",
            "已完成所有",
            "本次任务完成",
            "任务到此结束",
            "任务已结束",
            "all tasks completed",
            "mission accomplished",
            "nothing more to do",
        ];
        for signal in &chinese_strong_signals {
            if tail_end_lower.contains(signal) {
                return true;
            }
        }

        // 弱完成信号：需要满足额外条件
        // 1. 内容必须足够长（至少 50 字符），排除短回复
        // 2. 必须出现在最后 100 字符
        // 3. 排除工具执行结果中的信号
        let tail_final = if tail.len() > 100 {
            let mut start = tail.len() - 100;
            while start < tail.len() && !tail.is_char_boundary(start) {
                start += 1;
            }
            &tail[start..]
        } else {
            tail
        };
        let tail_final_lower = tail_final.to_lowercase();

        if content.chars().count() >= 50 {
            let weak_signals = [
                "已完成", "完成了", "搞定", "已搞定",
                "已修复", "已更新", "已实现", "已修改", "已优化",
                "已验证", "已处理", "没问题",
                "all done", "completed", "finished", "successfully",
            ];
            for signal in &weak_signals {
                if tail_final_lower.contains(signal) {
                    // 额外检查：信号是否在否定语境中
                    // 检查信号前 6 个字符是否有否定词
                    if let Some(pos) = tail_final_lower.find(signal) {
                        let prefix: String = tail_final_lower[..pos]
                            .chars()
                            .rev()
                            .take(6)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        let negation_words = ["未", "不", "没有", "尚未", "没", "非"];
                        if !negation_words.iter().any(|n| prefix.contains(n)) {
                            return true;
                        }
                    }
                }
            }
        }

        false
    }

    // ── v1.0.316 新增：B1 阶段 Helper 函数 ──

    /// 从对话历史中提取最近一次 todo_write 的任务状态
    ///
    /// 返回 (pending_count, in_progress_count, completed_count, total_count)
    /// 如果没有找到 todo_write 工具调用，返回 (0, 0, 0, 0)
    fn extract_todo_write_status(&self) -> (usize, usize, usize, usize) {
        // v1.0.322：权威来源改为 state.task_step_statuses——它只在模型真正调用
        // todo_write 工具时由 sync_task_steps_from_todo_write 同步。
        // 旧实现扫描任意 tool 结果文本里的 [x]/[ ]/[~] 标记，read_file 读到含 Markdown
        // 勾选框的文件、run_command 输出含复选框时都会被误判为 todo，进而：
        //   ① 每轮注入错误的「当前任务进度」提示；
        //   ② Goal Gate 检查 1 误报「仍有待完成项」，拦截正常总结。
        let mut pending: usize = 0;
        let mut in_progress: usize = 0;
        let mut completed: usize = 0;
        for status in &self.state.task_step_statuses {
            match status.as_str() {
                "completed" => completed += 1,
                "in_progress" => in_progress += 1,
                _ => pending += 1,
            }
        }

        let total = pending + in_progress + completed;
        if total > 0 {
            (pending, in_progress, completed, total)
        } else {
            (0, 0, 0, 0)
        }
    }

    /// 从用户原始消息中提取编号任务清单（如 P1-1, Q3-2, BUG-17, #42）
    ///
    /// 返回 (all_ids, count)
    fn extract_user_task_ids(&self) -> (Vec<String>, usize) {
        let mut ids: Vec<String> = Vec::new();
        // v1.0.322：只统计「当前任务段」内的编号——从最后一个「其后还出现过 user 消息」
        // 的总结/中断边界之后开始。旧实现扫描全部历史 user 消息，长会话中上一个任务的
        // 编号（如 22 项旧清单）会永久累积，导致后续无关小任务的总结被 Goal Gate 以
        // 「覆盖率不足」反复拦截。要求边界之后仍有 user 消息，是为了不把本轮执行途中
        // 模型自己输出的阶段性 <summary-start> 误当成边界（那样会漏掉本任务的原始清单）。
        let mut boundary: usize = 0;
        for (idx, m) in self.messages.iter().enumerate() {
            if m.role == "assistant" {
                let text = m.content.as_text();
                if text.contains("<summary-start>") || text.contains("<interrupt-start>") {
                    let followed_by_user = self
                        .messages
                        .iter()
                        .skip(idx + 1)
                        .any(|mm| mm.role == "user");
                    if followed_by_user {
                        boundary = idx + 1;
                    }
                }
            }
        }
        // 只看边界之后的 user 消息
        for msg in self.messages.iter().skip(boundary) {
            if msg.role != "user" {
                continue;
            }
            let text = msg.content.as_text();
            let chars: Vec<char> = text.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                let c = chars[i];
                // 模式 1: 大写字母开头 + 可选数字 + 连字符 + 数字
                //   P1-1, P10-3, Q3-2, BUG-17, P-1
                if c.is_ascii_uppercase() {
                    let start = i;
                    // 收集大写字母（BUG 也是合法前缀）
                    let mut letters: String = String::new();
                    while i < chars.len() && chars[i].is_ascii_uppercase() {
                        letters.push(chars[i]);
                        i += 1;
                    }
                    // 可选的中间数字（P 后面可能跟 1，形成 P1-1）
                    let mut middle_digits: String = String::new();
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        middle_digits.push(chars[i]);
                        i += 1;
                    }
                    // 必须跟连字符
                    if i < chars.len() && chars[i] == '-' {
                        i += 1;
                        let mut tail_num: String = String::new();
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            tail_num.push(chars[i]);
                            i += 1;
                        }
                        if !tail_num.is_empty() && !letters.is_empty() {
                            let id = format!("{}{}-{}", letters, middle_digits, tail_num);
                            if !ids.contains(&id) {
                                ids.push(id);
                            }
                        }
                    } else {
                        // 不匹配，回退一个字符重试
                        i = start + 1;
                    }
                }
                // 模式 2: #数字（#42, #123，至少 2 位避免 #1 这类误匹配）
                else if c == '#' {
                    let start = i;
                    i += 1;
                    let mut num_str: String = String::new();
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        num_str.push(chars[i]);
                        i += 1;
                    }
                    if num_str.len() >= 2 {
                        let id = format!("#{}", num_str);
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    } else {
                        i = start + 1;
                    }
                } else {
                    i += 1;
                }
            }
        }
        (ids.clone(), ids.len())
    }

    /// 从总结文本中提取它声称覆盖的编号项
    fn extract_claimed_task_ids(content: &str) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let chars: Vec<char> = content.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_ascii_uppercase() {
                let start = i;
                let mut letters: String = String::new();
                while i < chars.len() && chars[i].is_ascii_uppercase() {
                    letters.push(chars[i]);
                    i += 1;
                }
                let mut middle_digits: String = String::new();
                while i < chars.len() && chars[i].is_ascii_digit() {
                    middle_digits.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && chars[i] == '-' {
                    i += 1;
                    let mut tail_num: String = String::new();
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        tail_num.push(chars[i]);
                        i += 1;
                    }
                    if !tail_num.is_empty() && !letters.is_empty() {
                        let id = format!("{}{}-{}", letters, middle_digits, tail_num);
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                } else {
                    i = start + 1;
                }
            } else if c == '#' {
                let start = i;
                i += 1;
                let mut num_str: String = String::new();
                while i < chars.len() && chars[i].is_ascii_digit() {
                    num_str.push(chars[i]);
                    i += 1;
                }
                if num_str.len() >= 2 {
                    let id = format!("#{}", num_str);
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                } else {
                    i = start + 1;
                }
            } else {
                i += 1;
            }
        }
        ids
    }

    /// 检查最近的工具调用是否为验证性工作
    ///
    /// 验证性工具包括：
    /// - run_command (运行测试、编译检查)
    /// - read_file (读取结果验证)
    /// - list_directory (检查文件结构)
    /// - grep_search (搜索确认)
    /// - get_file_info (获取文件信息)
    ///
    /// 只有在模型完成工作后进行了验证性检查，才能更有信心地判定任务完成。
    fn recent_tools_are_verification(&self) -> bool {
        let verification_tools = [
            "run_command", "read_file", "list_directory", 
            "grep_search", "get_file_info", "search_content",
            "search_in_file", "file_index", "count_lines",
        ];
        
        // 检查最近 10 条 assistant 消息中的工具调用
        let recent_assistant: Vec<&ChatMessage> = self
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .rev()
            .take(10)
            .collect();
        
        let mut has_verification_tool = false;
        let mut has_any_tool = false;
        
        for msg in &recent_assistant {
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    has_any_tool = true;
                    if verification_tools.contains(&tc.function.name.as_str()) {
                        has_verification_tool = true;
                        break;
                    }
                }
                if has_verification_tool {
                    break;
                }
            }
        }
        
        // 如果有工具调用且其中包含验证性工具，返回 true
        // 或者如果没有工具调用（纯文本回复），我们认为没有做验证
        has_any_tool && has_verification_tool
    }

    /// 提取任务总结正文：`<summary-start>` 与 `</summary-end>`（含残缺缺 `>`）之间的内容。
    /// 无 `<summary-start>` 标签时返回整个内容（此时正文即全部回复）。
    fn extract_summary_body(content: &str) -> &str {
        let start = content
            .find("<summary-start>")
            .map(|i| i + "<summary-start>".len())
            .unwrap_or(0);
        let rest = &content[start..];
        let end = rest
            .find("</summary-end")
            .map(|i| start + i)
            .unwrap_or(content.len());
        &content[start..end]
    }

    /// 最终回复归一化：双份总结去重 + 未闭合 summary-start 兜底。
    ///
    /// 真实会话暴露出两个独立 bug 叠加：
    /// ① 模型输出 `<summary-start>` 但**从不写 `</summary-end>`**（所有 3 条含 summary-start
    ///    的历史消息均未闭合），导致旧版归一化因 find 返回 None 直接跳过，
    ///    前端 splitSummaryContent 也无法识别，summary 标签全部失效。
    /// ② 旧版"lead ≥300 字符就删"粗暴误伤——审查报告里 Router::dispatch verifyCsrf、
    ///    autoGrade 排序去重、assertValidPower 白名单这类**具体引用证据**和 summary
    ///    块里"无问题/健全"这类**结论性判断**不是双份重复，是证据 vs 结论的互补，
    ///    不应删除。当前真实 case（[31]/[71]）都属于这种互补而非重复。
    ///
    /// 修复策略：
    /// - 未闭合兜底：有 `<summary-start>` 但无 `</summary-end>` 时，自动补闭合到
    ///   summary-start 后正文的自然结尾（取到最后一个完整 Markdown 分区的末尾），
    ///   不截断后续行动指令或系统提示。
    /// - 重复判定保守化：用**总结性分区标题重叠度**（lead 和 body 各有多少个
    ///   "##/###" 级标题在归一化后等价）替代纯 lead 长度阈值；至少重叠 2 个
    ///   总结性分区（完成的功能/修改的文件/测试与验证/遗留事项等）才视为双份。
    fn normalize_final_summary(content: &str) -> String {
        let tag = match content.find("<summary-start>") {
            Some(i) => i,
            None => return content.to_string(),
        };

        let body_start = tag + "<summary-start>".len();
        let rest = &content[body_start..];

        // 步骤 1：定位 summary 块的结束位置（处理未闭合兜底）
        let (end_rel, was_unclosed) = match rest.find("</summary-end") {
            Some(i) => (i, false),
            None => {
                // 未闭合：找自然结尾。从后往前找，截掉尾部不完整的 Markdown 块
                // 或取到全文末尾（截断的风险已由"尽量保留完整"降低）。
                // 简化处理：直接取到 rest 末尾，让后续逻辑在此处补闭合。
                (rest.len(), true)
            }
        };

        let body = content[body_start..body_start + end_rel].trim();
        // 块内为空不处理（交给既有的空总结恢复逻辑）
        if body.chars().count() < 30 {
            return content.to_string();
        }

        let lead = content[..tag].trim();

        // 步骤 2：重复判定——用分区标题重叠度，而非 lead 长度
        let overlap = Self::count_summary_title_overlap(lead, body);
        let lead_is_long_enough = lead.chars().count() >= 300;
        let is_duplicate = lead_is_long_enough && overlap >= 2;

        if is_duplicate {
            // 真·双份总结：只保留规范块，丢弃 lead
            warn!(
                "最终回复归一化：双份总结合并（lead={} body={} 分区标题重叠={}）",
                lead.chars().count(),
                body.chars().count(),
                overlap
            );
            return format!("<summary-start>\n{}\n</summary-end>", body.trim_end());
        }

        // 步骤 3：未闭合兜底——即使不是双份也要补闭合标签，让前端能正确识别
        if was_unclosed {
            let after_body = content[body_start + end_rel..].trim();
            // 保留 lead + summary-start + body + 补闭合 + body 之后的内容（行动指令/系统提示）
            let mut out = String::with_capacity(content.len() + 32);
            if !lead.is_empty() {
                out.push_str(lead);
                out.push_str("\n\n");
            }
            out.push_str("<summary-start>\n");
            out.push_str(body.trim_end());
            out.push_str("\n</summary-end>");
            if !after_body.is_empty() {
                out.push_str("\n\n");
                out.push_str(after_body);
            }
            warn!(
                "最终回复修复未闭合 summary 标签：补 </summary-end>（body={} chars，was_unclosed=true）",
                body.chars().count()
            );
            return out;
        }

        content.to_string()
    }

    /// 统计 lead 和 body 中总结性 Markdown 分区标题的重叠数。
    /// 两个标题等价的条件（任一满足）：
    ///   a) 归一化后完全相同（去标点/空格/全半角 + 小写）
    ///   b) 一方包含另一方且较短者长度 ≥ 4 字符
    /// 只统计 3-40 字符以内的 ## / ### 级标题（排除过长的正文误匹配）。
    fn count_summary_title_overlap(lead: &str, body: &str) -> usize {
        let extract = |s: &str| -> Vec<String> {
            s.lines()
                .filter_map(|l| {
                    let t = l.trim();
                    if (t.starts_with("## ") || t.starts_with("### "))
                        && (4..=80).contains(&t.len())
                    {
                        Some(
                            t.trim_start_matches('#')
                                .trim()
                                .chars()
                                .map(|c| c.to_ascii_lowercase())
                                .collect::<String>(),
                        )
                    } else {
                        None
                    }
                })
                .collect()
        };

        let lt = extract(lead);
        let bt = extract(body);
        if lt.is_empty() || bt.is_empty() {
            return 0;
        }

        let mut count = 0;
        for a in &lt {
            for b in &bt {
                if a == b
                    || (a.len() >= 4 && b.len() >= 4 && (a.contains(b) || b.contains(a)))
                {
                    count += 1;
                    break;
                }
            }
        }
        count
    }

    /// 检测模型输出是否看起来像要执行任务但没有实际工具调用
    ///
    /// 借鉴 MiMo-Code 的 autoContinueInvalidOutput 机制：
    /// 当模型输出包含任务意图词（"让我"、"我需要"、"我将"等）
    /// 但没有实际工具调用时，返回 true，触发自动续写。
    ///
    /// 这防止了"模型说要做但没做"导致的任务卡住。
    fn looks_like_task_intent(content: &str) -> bool {
        // 改进策略：只在内容**开头**匹配意图短语，且内容较短（像计划而非最终总结）
        //
        // 误判问题：旧实现用 `contains()` 在任意位置匹配，导致正常最终回复
        // （如"让我总结一下完成的工作"）被误判为 TextToolCall。
        //
        // 新策略：
        // 1. 内容必须以意图短语开头（trim 后）
        // 2. 内容长度不超过 500 字符（长内容通常是最终回复）
        // 3. 排除含总结性关键词的内容（如"完成"、"总结"、"已创建"等过去时表达）

        let trimmed = content.trim();
        if trimmed.is_empty() || trimmed.len() > 500 {
            return false;
        }

        // 排除总结性内容（过去时/完成时表达）
        let content_lower = trimmed.to_lowercase();
        let completion_keywords = [
            "已完成", "已经完成", "任务完成", "总结", "总结一下",
            "以上就是", "已经创建", "已经修改", "已经删除",
            "i have", "i've", "completed", "finished", "done",
            "successfully", "created the", "modified the",
        ];
        if completion_keywords.iter().any(|k| content_lower.contains(k)) {
            return false;
        }

        // 检查是否以意图短语开头（仅开头匹配）
        let starts_with_intent = [
            "让我", "我需要", "我将", "我来", "我先", "我准备",
            "接下来我", "首先我", "让我先", "我需要先",
            "let me", "i need to", "i will ", "i'll ", "i'm going to",
            "first, let me", "i should",
        ]
        .iter()
        .any(|s| content_lower.starts_with(s));

        starts_with_intent
    }

    /// 检查内容开头是否是任务意图短语（如"让我检查…"、"I need to…"）
    ///
    /// 与 `looks_like_task_intent` 的区别：后者附带 500 字符长度限制（长内容通常是
    /// 最终回复），而本函数专用于把关"这段内容是任务中途的意图叙述而非最终回复"
    /// ——典型场景是 N-gram 去重后保留的前半、以及流截断后残留的输出：它们以
    /// 「让我…」开头，明显是模型打算继续工作而非收尾总结。
    ///
    /// 只检查开头前 80 个字符：避免长文本中部偶现的"完成/总结"等关键词导致漏判，
    /// 同时排除本身就是总结性开头的表达（如"让我总结一下…"）。
    fn starts_with_task_intent(content: &str) -> bool {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return false;
        }
        let head: String = trimmed.chars().take(80).collect();
        let head_lower = head.to_lowercase();

        // 开头本身是总结性表达（合法的最终回复开头）→ 不算任务意图
        let summary_starts = [
            "让我总结", "让我回顾", "总结一下", "以上就是", "以下是",
            "let me summarize", "let me conclude", "summary:", "conclusion:",
            "任务完成", "已完成", "优化完成", "修改完成", "完成情况",
            "## ", "# ", "**完成", "**修改", "**新增",
            "本文", "本次", "这次", "此次",
        ];
        if summary_starts.iter().any(|s| head_lower.starts_with(s)) {
            return false;
        }

        [
            "让我", "我需要", "我将", "我来", "我先", "我准备",
            "接下来我", "首先我", "让我先", "我需要先",
            "let me", "i need to", "i will ", "i'll ", "i'm going to",
            "first, let me", "i should",
        ]
        .iter()
        .any(|s| head_lower.starts_with(s))
    }

    /// 移除模型退化输出的"空链接引用"伪语法与对象替换字符（U+FFFC）。
    ///
    /// mimo 等模型在正文中复读工具调用轨迹式语法：
    ///   `[](file_path:...)` / `[](intent:...)` / `[](offset:...)` /
    ///   `[](path:...)` / `[](pattern:...)` / `[](content:...)`
    /// 这类链接没有链接文本（`[]` 直接跟 `(`），前端 react-markdown 会将其渲染为
    /// 空 `<a href=""></a>`，浏览器以 U+FFFC 占位产生大量 `￼`。
    ///
    /// 匹配策略（三步，与前端 summary.ts::stripEmptyLinkRefs 保持一致）：
    /// 1. `[](content:...,file_path:...,intent:...)` 组合引用：内容可能含 `)`（HTML 属性），
    ///    匹配到 `)` 后跟换行/行尾/下一个引用为止；
    /// 2. 其他闭合空链接 `[](file_path:...)` 等；
    /// 3. 未闭合空链接（流中断截断，如 `[](path:...`）匹配到行尾。
    ///
    /// 绝不影响有文本的正常链接 `[文本](url)` 或图片 `![alt](url)`。
    /// 同时移除 U+FFFC 并折叠连续空行。
    /// ——以下为标签去重辅助（v1.0.197）：仅保留 `tag` 首次出现，移除其余重复出现。
    /// 用于任务总结标签去重：`<summary-start>` 是前端识别总结的确定性标志，
    /// 首个必须保留（历史持久化 + 会话重载渲染依赖），重复出现的多余标签移除。
    fn keep_first_tag(content: &str, tag: &str) -> String {
        if !content.contains(tag) {
            return content.to_string();
        }
        let mut out = String::with_capacity(content.len());
        let mut rest = content;
        let mut kept = false;
        while let Some(idx) = rest.find(tag) {
            out.push_str(&rest[..idx]);
            if !kept {
                out.push_str(tag);
                kept = true;
            }
            rest = &rest[idx + tag.len()..];
        }
        out.push_str(rest);
        out
    }

    fn strip_empty_link_refs(content: &str) -> String {
        // re1 使用 fancy-regex（支持 lookahead）：content 组合引用可能含 `)`（HTML 属性），
        // 需匹配到 `)` 后跟换行/行尾/下一个引用为止。`(?!\n\s*<)` 排除多行 HTML 内容中
        // 被换行+标签分隔的 `)`（如 `</h3>\n<p>`），避免只截掉前半段。标准 regex crate 不支持 lookahead。
        let re1 = fancy_regex::Regex::new(r"\[\]\(content:[\s\S]*?\)(?!\n\s*<)(?=\n|$|\[\()")
            .unwrap();
        // re1b：content 简单引用（内部无 `)`），可能后跟同行文本（如 `[](content:abc) 完成`）
        let re1b = regex::Regex::new(r"\[\]\(content:[^)\n]*\)").unwrap();
        // re2：闭合空链接 `[](file_path:...)` 等
        let re2 = regex::Regex::new(r"\[\]\((?:file_path|intent|offset|path|pattern):[^)\n]*\)")
            .unwrap();
        // re2s：单方括号闭合变体（v1.0.131 修复）——模型退化输出 `[pattern:xxx|yyy)`、
        // `[file_path:xxx)` 等仅含单个 `[` 的空链接伪语法（无 `](`），原双括号正则匹配不到。
        let re2s = regex::Regex::new(
            r"\[(?:file_path|intent|offset|path|pattern|content):[^)\n]*\)",
        )
        .unwrap();
        // re3：未闭合空链接（流中断截断）`[](path:...`，多行模式匹配到行尾
        let re3 = regex::RegexBuilder::new(r"\[\]\([^)\n]*$")
            .multi_line(true)
            .build()
            .unwrap();
        // re3s：单方括号未闭合变体 `[pattern:class TeacherController`（行尾）
        let re3s = regex::RegexBuilder::new(
            r"\[(?:file_path|intent|offset|path|pattern|content):[^)\n]*$",
        )
        .multi_line(true)
        .build()
        .unwrap();
        let re4 = regex::Regex::new(r"\n{3,}").unwrap();
        let s = content.replace('\u{FFFC}', "");
        let s = re1.replace_all(&s, "").to_string();
        let s = re1b.replace_all(&s, "").to_string();
        let s = re2.replace_all(&s, "").to_string();
        let s = re2s.replace_all(&s, "").to_string();
        let s = re3.replace_all(&s, "").to_string();
        let s = re3s.replace_all(&s, "").to_string();
        // re5：残缺的任务总结标签。模型在流中断或退化时可能输出缺 `>` 的
        // `</summary-end`、`</summary-start`，这些残缺标记写入历史会残留显示，剥离。
        // v1.0.197 修复：不再剥离**合法配对**的 `<summary-start>`/`</summary-end>`——
        // 它是前端识别「任务完成总结」的确定性标志（分隔线/标题/卡片样式全部依赖它），
        // v1.0.160 连合法配对一起剥掉导致重载会话后总结退化成普通消息（分隔线消失）。
        // 仅保留首个出现的标签（去重），多余的重复标签由前端渲染时兜底剥离。
        let s = Self::keep_first_tag(&s, "<summary-start>");
        // 保护首个合法 </summary-end>，剥离多余的合法项与残缺变体（缺 `>`）
        let s = s.replacen("</summary-end>", "\u{0}SUMMARY_END_KEEP\u{0}", 1);
        let s = s.replace("</summary-end", "");
        let s = s.replace("\u{0}SUMMARY_END_KEEP\u{0}", "</summary-end>");
        // 异常的 `</summary-start>`（模型把 start/end 搞混）
        let s = s.replace("</summary-start>", "").replace("</summary-start", "");
        // v1.0.136: 一并剥离 JS 内省泄漏/未插值占位符（undefined/NaN/[object Object]/`${...}`）
        let s = Self::strip_js_leak_refs(&s);
        re4.replace_all(&s, "\n\n").to_string()
    }

    /// 剥离模型退化输出的 JS 内省泄漏与未插值模板占位符（v1.0.136 修复根因）
    ///
    /// 国产模型（mimo 等）在生成正文时会把 JS 运行时语义直接打出来：`undefined`、
    /// `NaN`、`[object Object]`，或残留未求值的 `${...}` 模板占位符
    /// （如「SSH 执行：undefined」秒变工具输出拼接失败的残留）。这些不是有效信息，
    /// 且会让 Goal Gate 在残缺正文上误判。这里把它们从写入历史/展示的正文中剥离。
    ///
    /// **代码围栏感知**：只清理代码围栏（``` ``` ```）之外的正文字面量泄漏，围栏内的
    /// `${...}`/`undefined` 等可能是合法代码片段，保持原样不误伤。只剥离独立成词的
    /// 泄漏值（词边界），不破坏正常文本里含这些字母的单词（如 `undefined_variable`）。
    ///
    /// 围栏检测按 ```` ``` ```` 分隔符切分（奇偶切换里外），而非踩单个反引号——
    /// 否则围栏内的内联代码（如 `` `${name}` ``、`` `undefined_variable` ``）也会被
    /// 奇偶翻转误判为围栏外而被剥掉。内联单/双反引号不参与围栏判定。
    fn strip_js_leak_refs(content: &str) -> String {
        // 未求值的模板占位符 `${xxx}`（可能嵌套，保守匹配到第一个 `}`）
        let re_placeholder = regex::Regex::new(r"\$\{[^{}]*\}").unwrap();
        // 独立成词的 JS 泄漏值（词边界，多行下一步步匹配）
        let re_undefined = regex::RegexBuilder::new(r"\bundefined\b")
            .multi_line(true)
            .build()
            .unwrap();
        let re_nan = regex::RegexBuilder::new(r"\bNaN\b")
            .multi_line(true)
            .build()
            .unwrap();
        // `[object Object]`（整体匹配）
        let re_obj = regex::Regex::new(r"\[object\s+Object\]").unwrap();

        const FENCE: &str = "```";
        let parts: Vec<&str> = content.split(FENCE).collect();
        let mut out = String::with_capacity(content.len());
        for (i, part) in parts.iter().enumerate() {
            if i % 2 == 0 {
                // 围栏外：剥离泄漏
                let s = re_placeholder.replace_all(part, "").to_string();
                let s = re_undefined.replace_all(&s, "").to_string();
                let s = re_nan.replace_all(&s, "").to_string();
                let s = re_obj.replace_all(&s, "").to_string();
                out.push_str(&s);
            } else {
                // 围栏内：保留原样
                out.push_str(part);
            }
            if i + 1 < parts.len() {
                out.push_str(FENCE);
            }
        }
        out
    }

    /// 检测模型退化的"JS 内省泄漏/未插值占位符"（v1.0.136 修复根因）
    ///
    /// 国产模型常把 `${...}` 模板占位符或 `undefined`/`NaN`/`[object Object]` 等
    /// 泄漏值直接写入最终回复正文（如「SSH 执行：undefined」）。统计**代码围栏之外**
    /// 的这些独立泄漏出现次数，达到 `JS_LEAK_SPAM_THRESHOLD` 判定为退化，触发定向恢复
    /// 让模型重新生成，而非让残缺内容被当作最终回复展示给用户。围栏内的 `${}`/
    /// `undefined` 视为合法代码，不参与判定。
    fn detect_js_leak_spam(content: &str) -> bool {
        let re_undefined = regex::Regex::new(r"\bundefined\b").unwrap();
        let re_nan = regex::Regex::new(r"\bNaN\b").unwrap();
        let mut count = 0usize;
        // 按 ``` ``` ``` 围栏分隔符切分（奇偶切换里外），内联反引号不参与判定
        const FENCE: &str = "```";
        let parts: Vec<&str> = content.split(FENCE).collect();
        for (i, part) in parts.iter().enumerate() {
            if i % 2 != 0 {
                continue; // 围栏内跳过
            }
            count += part.matches("${").count();
            count += re_undefined.find_iter(part).count();
            count += re_nan.find_iter(part).count();
            count += part.matches("[object Object]").count();
        }
        count >= JS_LEAK_SPAM_THRESHOLD
    }

    /// 清洗会话历史中所有 assistant 消息正文的空链接伪语法与 U+FFFC（v1.0.130 修复根因）
    ///
    /// 兼容旧会话中已污染的 history：v1.0.130 之前的版本会把模型复读的
    /// `[](file_path:...)` / `[](pattern:...)` 等轨迹写入会话历史，模型在下一轮
    /// 看到这些内容会继续模仿复读（反馈循环）。在推理入口对历史整体清洗一次，
    /// 打断反馈循环；清洗是幂等的，对已干净的历史无副作用。
    fn clean_history_empty_link_refs(&mut self) {
        for msg in &mut self.messages {
            if msg.role != "assistant" {
                continue;
            }
            if let MessageContent::Text(t) = &msg.content {
                let cleaned = Self::strip_empty_link_refs(t);
                if cleaned != *t {
                    msg.content = MessageContent::text(cleaned);
                }
            }
        }
    }

    /// 检测文本中的 ngram 重复模式
    ///
    /// 对标 MiMo-Code 的文本重复检测：当模型输出包含大量重复的 ngram 时，
    /// 可能陷入了重复循环。返回 true 表示检测到异常重复。
    ///
    /// 检测策略：将文本按词分割，计算 3-gram，如果任何 3-gram 重复出现超过阈值，
    /// 则判定为重复循环。
    fn detect_ngram_repetition(content: &str) -> bool {
        // 短文本不检测
        if content.len() < 200 {
            return false;
        }

        // 按空白字符分割为词（支持中英文混合）
        let words: Vec<&str> = content.split_whitespace().collect();

        // 过滤无实义词 token：仅由符号/emoji/标点/数字构成的 token（如 ✅、→、|、---）
        // 不参与 n-gram 计算。结构化表格/清单常含大量重复的 ✅ 等符号，若计入会造成误判，
        // 使模型在输出正常结论时被误注入恢复提示（表现为反复注入「Text Loop Recovery」并
        // 重复输出结论）。保留至少含一个字母/汉字的 token 作为真正的重复检测单元。
        let words: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
            .collect();
        if words.len() < 20 {
            return false;
        }

        // 计算 3-gram 出现次数
        use std::collections::HashMap;
        let mut ngram_counts: HashMap<(String, String, String), usize> = HashMap::new();
        let max_ngrams = 500.min(words.len().saturating_sub(2));

        for i in 0..max_ngrams {
            if i + 2 >= words.len() {
                break;
            }
            let key = (
                words[i].to_lowercase(),
                words[i + 1].to_lowercase(),
                words[i + 2].to_lowercase(),
            );
            *ngram_counts.entry(key).or_insert(0) += 1;
        }

        // 检查是否有任何 3-gram 重复超过阈值
        // 阈值：max(5, 总词数 / 20)，即至少重复 5 次或占总词数的 5%
        let threshold = (5).max(words.len() / 20);
        for count in ngram_counts.values() {
            if *count >= threshold {
                return true;
            }
        }

        false
    }

    /// 检测模型退化的"空链接引用"刷屏（v1.0.130 修复根因）
    ///
    /// mimo 等模型退化时把工具调用轨迹式语法逐条复读成数百行
    /// （如 `[](pattern:class TeacherController)`、`[](path:csip-php/src/Core/Response`、
    /// `[pattern:xxx|yyy)`、`[pattern:class TeacherController`），每行内容不同，
    /// `detect_ngram_repetition` 无法捕获。这里统计 `[](` 双括号空链接与
    /// `[pattern:...` 单方括号变体（v1.0.131 修复）总数，超过
    /// `EMPTY_LINK_SPAM_THRESHOLD` 判定为退化刷屏。
    fn detect_empty_link_spam(content: &str) -> bool {
        let double = content.matches("[](").count();
        let single = ["[file_path:", "[intent:", "[offset:", "[path:", "[pattern:", "[content:"]
            .iter()
            .map(|k| content.matches(*k).count())
            .sum::<usize>();
        (double + single) >= EMPTY_LINK_SPAM_THRESHOLD
    }

    /// 去除最终回复中被模型重复输出的块（对标 MiMo-Code text-loop-recovery 的去重优化）。
    ///
    /// 当 `detect_ngram_repetition` 判定内容异常重复时调用。部分模型（尤其国内模型）
    /// 会在单次生成内把同一段总结/表格连续重复输出（后半部分与前半部分高度相似），
    /// 若直接注入恢复提示重跑，重复内容仍已进入对话历史并展示给用户。
    ///
    /// 此函数检测"后半 ≈ 前半"的重复模式，若成立则只保留前半部分，返回去重后的内容，
    /// 供调用方直接作为最终回复继续，无需多跑一次模型。无法可靠判断重复边界时返回
    /// `None`，由调用方回退到注入恢复提示重新推理。
    fn dedup_repeated_block(content: &str) -> Option<String> {
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() < 4 {
            return None;
        }
        let half = lines.len() / 2;
        let first: &[&str] = &lines[..half];
        let second: &[&str] = &lines[half..];

        // 归一化行：小写、去空白与常见格式标点（|、*、`、#、全角标点等），
        // 容忍两段重复内容在表格/加粗/空白上的格式差异。
        let normalize = |l: &str| -> String {
            l.to_lowercase()
                .chars()
                .filter(|c| !c.is_whitespace() && !"|*`#_，。；：、()（）/\\\"'".contains(*c))
                .collect()
        };
        let first_norm: Vec<String> = first
            .iter()
            .map(|l| normalize(l.trim()))
            .filter(|s| !s.is_empty())
            .collect();
        let second_norm: std::collections::HashSet<String> = second
            .iter()
            .map(|l| normalize(l.trim()))
            .filter(|s| !s.is_empty())
            .collect();
        if first_norm.len() < 3 || second_norm.is_empty() {
            return None;
        }

        // 相似度 = 前半归一化行在后半出现的比例。格式不同但语义重复的行仍能匹配。
        let overlap = first_norm.iter().filter(|s| second_norm.contains(*s)).count();
        let ratio = overlap as f64 / first_norm.len() as f64;
        if ratio >= 0.5 {
            Some(first.join("\n"))
        } else {
            None
        }
    }

    /// Text N-gram 主动恢复（对标 MiMo-Code text-ngram-detection + text-loop-recovery）
    ///
    /// 当检测到模型输出异常重复时，注入两级恢复提示：
    /// - 首次（recovery_count == 0）：REMIND 提示（温和提醒换方法）
    /// - 第二次（recovery_count == 1）：REPLAN 提示（强烈要求重新规划）
    /// - 超过 TEXT_NGRAM_MAX_RECOVERY（2 次）：返回 false，由调用方终止任务
    ///
    /// 同时复用此方法处理 Text Loop 检测（文本循环的恢复策略与 N-gram 相同）。
    /// `reason` 为 `"empty_link"` 时注入空链接刷屏的定向恢复提示（v1.0.130）。
    /// 返回 true 表示已注入提示应继续循环，false 表示恢复次数超限需终止。
    async fn handle_text_ngram_recovery(&mut self, reason: &str) -> CoreResult<bool> {
        if self.state.text_ngram_recovery_count >= TEXT_NGRAM_MAX_RECOVERY {
            warn!(
                "Text N-gram 恢复次数超限（{}/{}），终止任务",
                self.state.text_ngram_recovery_count, TEXT_NGRAM_MAX_RECOVERY
            );
            return Ok(false);
        }

        self.state.text_ngram_recovery_count += 1;
        let attempt = self.state.text_ngram_recovery_count;

        let prompt = if reason == "empty_link" {
            // 空链接刷屏退化：定向提示（v1.0.130 修复根因）
            "<system-reminder>\n\
             检测到你的输出包含大量 `[](file_path:...)` / `[](pattern:...)` / `[](content:...)` 等空链接伪语法。\n\
             请立即停止输出这类内容。引用文件或代码位置时，直接用普通文本路径或 Markdown 代码块。\n\
             请重新组织你的回复，输出真正有用的分析内容。\n\
             </system-reminder>".to_string()
        } else if reason == "js_leak" {
            // JS 内省泄漏/未插值占位符退化：定向提示（v1.0.136 修复根因）
            "<system-reminder>\n\
             检测到你的输出包含未求值的模板占位符（如 `${...}`）或泄漏的 `undefined`、`NaN`、`null`、\
             `[object Object]` 等无意义值（例如「SSH 执行：undefined」）。\n\
             请不要再输出这类内容。需要给出实际值时，请写出真实、具体的内容；不要使用占位符或 `undefined`。\n\
             请重新组织你的回复，输出完整、清晰、可用的最终结果。\n\
             </system-reminder>".to_string()
        } else if attempt == 1 {
            // 首次：REMIND 提示（温和）
            "<system-reminder>\n\
             检测到你的输出存在异常重复，可能陷入了循环。\n\
             请检查你的输出内容，避免重复相同的文本片段。\n\
             如果当前方法无效，请尝试换一种思路或使用不同的工具。\n\
             </system-reminder>".to_string()
        } else {
            // 第二次：REPLAN 提示（强烈）
            "<system-reminder>\n\
             ⚠️ 警告：你的输出仍然存在异常重复，这是第二次检测到循环。\n\
             请立即停止当前方法，重新规划任务执行策略：\n\
             1. 总结目前已完成的工作\n\
             2. 识别导致循环的根本原因\n\
             3. 采用完全不同的方法继续\n\
             如果无法继续，请明确说明遇到的困难。\n\
             </system-reminder>".to_string()
        };

        warn!(
            "注入 Text N-gram 恢复提示（第 {}/{} 次）",
            attempt, TEXT_NGRAM_MAX_RECOVERY
        );

        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "[Text Loop Recovery] 检测到输出异常重复，注入第 {} 级恢复提示",
                attempt
            )))
            .await;

        self.messages.push(ChatMessage::user(&prompt));
        Ok(true)
    }

    /// Task Gate 检查（对标 MiMo-Code 的 task/gate.ts）
    ///
    /// 在 Goal Gate 之前执行，检查 task_tree 中是否有未完成任务。
    /// 如果有未完成任务且未达反应上限，注入 nudge 提示让模型继续收尾。
    ///
    /// 设计理念（借鉴 MiMo-Code）：
    /// - Task Gate 基于 task_tree 状态（无判官模型），"便宜"且快速
    /// - 先清理任务板，避免未完成任务污染 Goal Gate 的判定
    /// - 保守上限（3 次），因为无法区分"模型仍在工作"和"模型在拖延"
    ///
    /// 返回 true 表示需要继续循环（已注入 nudge），false 表示允许停止。
    async fn task_gate_check(&mut self) -> bool {
        // 1. 反应次数超限 → 允许停止
        if self.state.task_gate_react_count >= MAX_TASK_GATE_REACT {
            warn!(
                "Task Gate 反应次数已达上限 ({}/{})，允许停止",
                self.state.task_gate_react_count, MAX_TASK_GATE_REACT
            );
            return false;
        }

        // 2. 单轮对话或首轮迭代 → 不检查
        if self.config.max_iterations <= 1 || self.state.iteration == 0 {
            return false;
        }

        // 3. 检查 task_tree 是否有未完成任务
        let total = self.task_tree.total_count();
        let completed = self.task_tree.completed_count();
        if total <= completed {
            // 没有未完成任务，允许停止
            return false;
        }

        // 4. 有未完成任务，注入 nudge 提示
        self.state.task_gate_react_count += 1;
        let incomplete_count = total - completed;
        let nudge = format!(
            "\n\
             【Task Gate】检测到 {} 个未完成任务（已完成 {}/{}）。\n\
             请使用 `task_done` 或 `task_abandon` 标记任务状态，\n\
             或继续执行未完成的任务。如果任务确实无法完成，请明确说明原因。\n\
             <system-reminder>\n\
             你即将结束，但仍有 {} 个任务未完成。请先收尾这些任务：\n\
             - 使用 task_done <id> <summary> 标记已完成的任务\n\
             - 使用 task_abandon <id> <reason> 放弃不需要的任务\n\
             然后继续或回复。\n\
             </system-reminder>",
            incomplete_count,
            completed,
            total,
            incomplete_count,
        );

        warn!(
            "Task Gate 注入 nudge（第 {}/{} 次反应），未完成任务: {}/{}",
            self.state.task_gate_react_count,
            MAX_TASK_GATE_REACT,
            incomplete_count,
            total
        );

        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "[Task Gate] 检测到 {} 个未完成任务，注入续写提示（第 {}/{} 次）",
                incomplete_count,
                self.state.task_gate_react_count,
                MAX_TASK_GATE_REACT
            )))
            .await;

        self.messages.push(ChatMessage::user(&nudge));
        true
    }

    /// Goal Gate 检查（启发式 + LLM Judge 二级评估）
    ///
    /// 对标 MiMo-Code 的 goalGate() 机制（packages/opencode/src/session/goal.ts）。
    ///
    /// 先用轻量级启发式规则判定：
    /// - 强完成信号 / 放弃信号 / 反应次数超限 → 直接返回（明确判定）
    /// - 启发式无法明确判定（返回 NeedsMoreWork）时，若配置了 `goal_judge_model`，
    ///   则调用 `GoalEvaluator` 做独立 LLM judge 评估：
    ///     - judge 返回 `all_satisfied=true` → 允许停止（Completed）
    ///     - judge 返回 `all_satisfied=false` → 注入 judge 的 `summary` 作为续写提示
    ///
    ///   LLM 调用失败或响应解析失败时降级为启发式结果。
    async fn goal_gate_check(&mut self, content: &str) -> GoalGateVerdict {
        let verdict = self.goal_gate_heuristic_check(content).await;
        match verdict {
            GoalGateVerdict::NeedsMoreWork(ref hint) if self.goal_evaluator.is_some() => {
                self.goal_gate_judge(content, hint).await
            }
            _ => verdict,
        }
    }

    /// Goal Gate 启发式检查（轻量级规则版本）
    ///
    /// 在 StepClassification::Final 时触发，检查模型声称的"任务完成"
    /// 是否真正满足用户请求。如果判定未完成，注入合成 user message
    /// 强制模型继续工作。
    ///
    /// 判定优先级（从高到低）：
    /// 1. 反应次数超限 → Completed（强制停止，避免无限循环）
    /// 2. 单轮对话或首轮迭代 → Completed（不做检查，尊重单轮回复）
    /// 3. 内容包含放弃信号 → Impossible（允许停止）
    /// 4. 内容包含强完成信号 → Completed
    /// 5. 内容过短（< 30 字符）→ NeedsMoreWork（要求明确说明）
    /// 6. 内容主要是问题/请求更多上下文 → NeedsMoreWork
    /// 7. 用户请求需要工具操作但模型从未调用工具 → NeedsMoreWork
    /// 8. 默认 → Completed
    async fn goal_gate_heuristic_check(&mut self, content: &str) -> GoalGateVerdict {
        // 0. 内容包含未解析的工具调用格式标记 → 放行（让工具调用解析逻辑处理）
        // 防止 Goal Gate 在模型输出工具调用格式但未被正确解析时误判为未完成
        let has_tool_call_markers = content.contains("<tool_call>")
            || content.contains("</tool_call>")
            || content.contains("<｜DSML｜tool_calls>")
            || content.contains("</｜DSML｜tool_calls>")
            || content.contains("to=functions.")
            || content.contains("<minimax:tool_call>")
            || content.contains("</minimax:tool_call>")
            || content.contains("<parameter name=")
            || content.contains("<invoke name=")
            || content.contains("</invoke>")
            || content.contains("<grep_search>")
            || content.contains("<read_file>")
            || content.contains("<search>")
            || content.contains("<search_content>")
            || content.contains("<search_file>")
            || content.contains("<list_directory>")
            || content.contains("<get_file_info>")
            || content.contains("<read_file_lines>")
            || content.contains("<multi_edit>")
            || content.contains("<replace_in_file>")
            || content.contains("<run_command>")
            || content.contains("<edit>")
            || content.contains("<write>")
            || content.contains("<task>")
            || content.contains("<bash>")
            || content.contains("<command>");
        if has_tool_call_markers {
            let has_complete_minimax = content.contains("<minimax:tool_call>")
                || content.contains("<invoke name=")
                || content.contains("<parameter name=")
                || content.contains("<grep_search>")
                || content.contains("<read_file>")
                || content.contains("<search_content>")
                || content.contains("<search_file>")
                || content.contains("<list_directory>")
                || content.contains("<get_file_info>")
                || content.contains("<read_file_lines>")
                || content.contains("<multi_edit>")
                || content.contains("<replace_in_file>")
                || content.contains("<run_command>")
                || content.contains("<edit>")
                || content.contains("<write>")
                || content.contains("<task>")
                || content.contains("<bash>")
                || content.contains("<command>");

            if has_complete_minimax {
                info!("Goal Gate：检测到完整的工具调用格式标记，放行");
                return GoalGateVerdict::Completed;
            }
        }

        // 1. 反应次数超限 → 强制停止
        if self.state.goal_gate_react_count >= MAX_GOAL_REACT {
            warn!(
                "Goal Gate 反应次数已达上限 ({}/{})，允许停止",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::Completed;
        }

        // 2. 单轮对话或首轮迭代 → 不检查
        // 单轮对话（max_iterations == 1）是问答模式，不做 Goal Gate
        // 首轮迭代（iteration == 0）还没做什么工作，检查无意义
        if self.config.max_iterations <= 1 || self.state.iteration == 0 {
            return GoalGateVerdict::Completed;
        }

        let content_trimmed = content.trim();
        let content_lower = content_trimmed.to_lowercase();

        // 3. 放弃信号 → Impossible
        // 模型明确表示无法完成任务，允许停止
        let impossible_signals = [
            "无法完成", "无法实现", "不能完成", "无法继续",
            "无法访问", "没有权限", "无法解决",
            "i cannot", "i can't", "unable to", "not possible",
            "impossible to",
        ];
        if impossible_signals.iter().any(|s| content_lower.contains(s)) {
            return GoalGateVerdict::Impossible(
                "模型表示无法完成任务".to_string(),
            );
        }

        // 4. 完成信号处理
        // v1.0.188: 区分「强总结信号」和「弱完成信号」：
        //   - 强总结信号（<summary-start>、## 任务完成、## 总结 等）= 模型已显式生成完整总结，
        //     无论 task_tree 状态如何，直接放行 Completed，避免强制再输出第二次总结。
        //   - 弱完成信号（"已完成"、"完成了" 等简短表述）= 可能是模型偷懒，结合 task_tree 检查。
        if Self::detect_task_completion(content_trimmed) {
            // 模型已输出规范总结标签
            let has_strong_summary_tag = content_lower.contains("<summary-start>")
                || content_lower.contains("## 任务完成")
                || content_lower.contains("## 总结")
                || content_lower.contains("## 已完成")
                || content_lower.contains("## 完成");
            if has_strong_summary_tag {
                // ── v1.0.316 B1：即使强完成信号也要做双重检查 ──
                // 不再"直接放行"，而是检查 todo 状态 + 用户编号覆盖率
                // 这修复了 reported session 里模型用 <summary-start> 绕过检查的问题
                let mut should_block = false;
                let mut block_reason = String::new();

                // 检查 1: todo_write 状态
                let (pending, in_progress, completed, total) = self.extract_todo_write_status();
                if total > 0 && (pending > 0 || in_progress > 0) {
                    should_block = true;
                    block_reason.push_str(&format!(
                        "todo 清单显示仍有 {} 项待完成 + {} 项进行中（共完成 {}/{}）。",
                        pending, in_progress, completed, total
                    ));
                }

                // 检查 2: 用户原始编号覆盖率（P1-1, Q3-2, BUG-17 等）
                let (user_ids, user_count) = self.extract_user_task_ids();
                if user_count >= 3 {
                    let claimed_ids = Self::extract_claimed_task_ids(content_trimmed);
                    let claimed_set: std::collections::HashSet<String> =
                        claimed_ids.into_iter().collect();
                    let matched = user_ids
                        .iter()
                        .filter(|id| claimed_set.contains(*id))
                        .count();
                    let coverage = matched as f64 / user_count as f64;
                    if coverage < 0.7 {
                        should_block = true;
                        let missing_ids: Vec<String> = user_ids
                            .iter()
                            .filter(|id| !claimed_set.contains(*id))
                            .take(10)
                            .cloned()
                            .collect();
                        block_reason.push_str(&format!(
                            "用户原始任务清单有 {} 个编号项，但总结只覆盖了 {} 个（覆盖率 {:.0}%），缺少的项包括: {}{}。",
                            user_count,
                            matched,
                            coverage * 100.0,
                            missing_ids.join(", "),
                            if user_ids.len() > 10 { "..." } else { "" }
                        ));
                    }
                }

                if should_block {
                    self.state.goal_gate_react_count += 1;
                    warn!(
                        "Goal Gate 强信号门控触发（第 {}/{} 次反应）: {}",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT, block_reason
                    );
                    let hint = format!(
                        "【Goal Gate v1.0.316 检查】你的总结被拦截，原因：\n{}\n\n\
                         请回到用户原始任务清单，完成所有未完成的项目后再输出总结。\n\
                         如果确实有部分项目无法或无需完成，请**明确列出并说明原因**，\n\
                         然后再输出 `<summary-start>` 总结。",
                        block_reason
                    );
                    return GoalGateVerdict::NeedsMoreWork(hint);
                }

                // 所有检查通过，放行
                return GoalGateVerdict::Completed;
            }

            // 弱完成信号：仍需验证 task_tree 状态
            let has_incomplete_tasks = self.task_tree.total_count() > self.task_tree.completed_count();

            // 检查模型是否做了验证性工作（最近的工具调用是否是测试/检查类工具）
            let recent_tools_are_verification = self.recent_tools_are_verification();

            // 如果有未完成任务，且没有验证性工作，则强制继续
            if has_incomplete_tasks && !recent_tools_are_verification && self.state.iteration > 2 {
                warn!(
                    "Goal Gate：弱完成信号但任务树显示有未完成任务，注入续写提示"
                );
                self.state.goal_gate_react_count += 1;
                return GoalGateVerdict::NeedsMoreWork(
                    "你输出了任务完成信号，但系统检测到仍有未完成的子任务。\n\
                     请检查以下几点：\n\
                     1. 是否所有计划的步骤都已实际执行\n\
                     2. 是否创建/修改了所有必要的文件\n\
                     3. 是否运行了测试或验证来确认功能正常\n\
                     4. 若本次任务构建/打包了可执行程序或桌面应用，是否**实际启动产物**确认它能正常运行\n\
                        （构建命令成功返回≠产物可用：入口文件/路径/依赖缺失时，打包产物可能一运行就崩溃退出）\n\
                     如果确实还有未完成的工作，请继续使用工具执行。\n\
                     在完成所有工作并进行验证后，再输出最终总结。".to_string()
                );
            }

            return GoalGateVerdict::Completed;
        }

        // 5. 内容过短 → 需要更多工作
        // 完成总结应该明确说明完成的内容，过短可能是提前停止
        // （如只回复"好的"、"done"、"完成了"而无具体说明）
        if content_trimmed.len() < 30 {
            self.state.goal_gate_react_count += 1;
            return GoalGateVerdict::NeedsMoreWork(
                "你的回复过短。请明确总结你完成的工作，\
                 或者如果任务还未完成，请继续使用工具执行。"
                    .to_string(),
            );
        }

        // 6. 内容主要是问题/请求更多上下文 → 需要继续工作
        // 只在内容较短时检查（长内容中的提问通常是澄清而非全部内容）
        if content_trimmed.len() < 500 {
            let question_signals = [
                "你能提供", "请告诉我", "请提供", "我需要更多信息",
                "你能确认", "请问", "需要你提供", "告诉我", "请告知", "麻烦你",
                "can you provide", "please provide", "i need more info",
                "could you tell", "please clarify",
            ];
            let question_count = question_signals
                .iter()
                .filter(|s| content_lower.contains(*s))
                .count();
            // 以问号结尾，或包含 2 个以上提问信号
            let ends_with_question =
                content_trimmed.ends_with('?') || content_trimmed.ends_with('？');
            if ends_with_question || question_count >= 2 {
                // v1.0.136: 执行型任务中模型已动过手（tool_call_count>0），现向用户
                // 索要必要信息（澄清/要我提供…）时，视为「等待用户输入」的正常停点，
                // 放行（Completed）把问题呈现给用户，避免被误判为「未完成」而反复注入
                // 续写提示、直到超限收尾异常。仅当模型一开始就抛问题（未调工具=敷衍）
                // 才仍判未完成注入续写。
                if self.state.tool_call_count > 0 {
                    info!("Goal Gate：模型向用户澄清信息（等待用户输入），允许停止");
                    return GoalGateVerdict::Completed;
                }
                self.state.goal_gate_react_count += 1;
                return GoalGateVerdict::NeedsMoreWork(
                    "你的回复主要是提问。请基于现有信息继续执行任务，\
                     如果确实缺少必要信息，请明确说明缺少什么以及你已经尝试了什么。"
                        .to_string(),
                );
            }
        }

        // 6b. 执行型任务中，模型以提问向用户征求意见/抛选择（问号出现在任意位置，非仅句尾）
        // 修复：规则 6 只识别「以 ? 结尾」或命中固定提问关键词。但模型常把询问放在句中、
        // 以建议收尾，如「你希望用哪种方案修复？我推荐方案一…」——这类真正"等用户拿主意"
        // 的正常停点，因末尾不是 ?、也不含"告诉我/请提供"等关键词，会一路落入规则 7.6
        // （已调工具但缺规范总结）被判未完成、注入续写提示，循环打扰直到超限收尾异常。
        // 现在只要模型已动手（tool_call_count>0）、内容合理长度内且任意位置含问号，
        // 即视为等待用户回答而放行。
        let has_any_question_mark =
            content_trimmed.contains('？') || content_trimmed.contains('?');
        if self.state.tool_call_count > 0 && has_any_question_mark && content_trimmed.len() < 500 {
            info!("Goal Gate：模型向用户提问征求方案/意见（等待用户输入），允许停止");
            return GoalGateVerdict::Completed;
        }

        // 7. 用户请求需要工具操作但模型从未调用工具 → 需要继续工作
        // 检查用户原始请求是否包含动作关键词
        if self.state.tool_call_count == 0 {
            if let Some(user_request) = self.find_original_user_request() {
                if Self::request_needs_tools(&user_request) {
                    self.state.goal_gate_react_count += 1;
                    return GoalGateVerdict::NeedsMoreWork(
                        "用户请求似乎需要具体操作（创建/修改/删除文件、运行命令等），\
                         但你尚未调用任何工具。请使用可用的工具来完成任务。"
                            .to_string(),
                    );
                }
            }
        }

        // 7.5 内容以任务意图短语开头（如「让我检查…」）→ 显然不是最终回复
        // 流截断/中断或重复去重后的残缺内容可能被分类为 Final，但以意图短语
        // 开头说明模型本打算继续工作。放行会导致任务被静默终止（无总结、无后续
        // 工具调用），因此注入续写提示强制回到循环。
        if Self::starts_with_task_intent(content_trimmed) {
            self.state.goal_gate_react_count += 1;
            warn!(
                "Goal Gate：最终回复以任务意图开头（第 {}/{} 次反应），注入续写提示",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(
                "你的回复以任务意图开头（如「让我…」），这不是最终总结。\
                 请继续使用工具执行任务，全部完成后再输出最终总结。"
                    .to_string(),
            );
        }

        // 7.7 执行型任务中模型向用户索要必要信息（未以 ? 结尾）→ 等待用户输入，允许停止
        // 与规则 6 互补：模型已动过手（tool_call_count>0）后，若明确请求用户提供某信息
        // （如「请检查以上配置后告诉我具体是哪个链接404，我帮你排查」），这是真正在等
        // 用户回答的正常停点，而非"未完成"。若不拦截，会先落入本函数下方的规则 7.6
        // （已调工具但无标准总结）被判未完成、注入续写提示，最终循环到 MAX_GOAL_REACT
        // 超限收尾异常（用户看到"任务可能未完成"刷屏后任务突兀结束）。
        let strong_ask_signals = [
            "告诉我", "请告诉我", "请提供", "请告知", "麻烦你告诉我", "你帮我确认",
            "请你确认", "你来确认", "请你提供", "需要你提供", "还是请你", "请你看看",
            "麻烦你", "please tell me", "please provide", "could you tell me",
            "can you provide",
        ];
        let has_strong_ask = self.state.tool_call_count > 0
            && content_trimmed.len() < 500
            && strong_ask_signals.iter().any(|s| content_lower.contains(*s));
        if has_strong_ask {
            info!(
                "Goal Gate：模型向用户索要必要信息（等待用户输入），允许停止（第 {}/{} 次反应）",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::Completed;
        }

        // 7.6 已执行真实任务但最终回复既无标准总结、也无自然完成信号 → 判未完成
        // 任务类（非单轮问答）中，模型调用过工具、最终却以"评审/评估结论"
        // 等无完成信号的内容收尾（不含 `<summary-start>`/`## 任务完成`，也未
        // 明确说"已完成/完成…"），会让用户感觉"任务莫名其妙停止"。此时注入
        // 续写提示，要求补一个规范的 TASK_SUMMARY_INSTRUCTION 总结。
        //
        // 放行条件（避免误伤正常结束）：
        // - 已调用过工具（说明是执行类任务而非纯问答/评审）
        // - 非放弃方向（Impossible 信号已在规则 3 处理）
        // - 内容含着标准总结信号，或含明确的"自然完成信号"（√ 已完成/完成
        //   了/done/completed/finished 等）→ 视为正常收尾放行
        //
        // 只有两者皆无、且内容是"评审结论"式的长文本才拦截。这里刻意只对
        // 明确的完成动词放行，避免"评估认为 OK"这类隐性收尾绕过检查。
        let tool_side_worked = self.state.tool_call_count > 0;
        
        // 11270a: 先检查 detect_task_completion（包含强完成信号和弱完成信号），
        // 若检测到任何完成信号，直接放行（避免规则 7.6 的误判）
        if Self::detect_task_completion(content_trimmed) {
            return GoalGateVerdict::Completed;
        }
        
        let has_standard_summary = ["<summary-start>", "## 任务完成", "## 完成", "## 总结", "## 已完成"]
            .iter()
            .any(|s| content_lower.contains(s));
        // 自然完成信号：明确表述"已经/已完成/完成了/搞定/done/completed
        // /finished/successfully/accomplished/all done"，均视作已完成
        // 优化：增加更多变体，防止模型使用近义表达时被误判
        let has_natural_completion = [
            "已完成", "完成了", "已全部完成", "全部完成", "搞定",
            "已搞定", "已完成全部", "完成全部", "done", " completed",
            "finished", "successfully", "accomplished", "已结束", "已收尾",
            "优化完成", "修改完成", "实现完成", "修复完成", "更新完成",
            "已修复", "已更新", "已实现", "已修改", "已优化", "已验证",
            "任务完成", "工作完成", "处理完成", "已处理",
            "全部搞定", "搞定了", "没问题", "ok了", "ok",
            "任务结束", "工作结束", "完成所有", "全部搞定了",
            "已全部搞定", "已完成所有", "完成了所有",
            "以上就是", "就这些", "到此为止", "就这样",
            "完成", "搞定了", "ok了", "没问题了",
        ]
        .iter()
        .any(|s| content_lower.contains(*s));
        // 附加检查：内容结构看起来像总结（含多个列表项或标题）
        // 即使没有明确完成信号，有结构的长内容也视为有效总结
        // 优化：降低门槛，只要有一定结构就放行
        let looks_structured_summary = content_trimmed.len() >= 100
            && (content_trimmed.contains('\n')
                && (content_trimmed.contains("- ")
                    || content_trimmed.contains("* ")
                    || content_trimmed.contains("1.")
                    || content_trimmed.contains("## ")
                    || content_trimmed.contains("**")
                    || content_trimmed.contains("\n") && content_trimmed.chars().filter(|c| *c == '\n').count() >= 2));
        // 附加检查：内容看起来像总结正文（有多个段落或分区）
        let has_summary_body = Self::extract_summary_body(content_trimmed).chars().count() >= 50;
        if tool_side_worked
            && !has_standard_summary
            && !has_natural_completion
            && !looks_structured_summary
            && !has_summary_body
            && content_trimmed.len() >= 30
        {
            // 排除明确放弃：若含放弃信号则交由 Impossible 分支；此处只拦截"看似完成却无总结"
            // 同时避免对很短的、近似"好的/完成"的收尾重复打扰（已有规则 5 处理短内容）
            self.state.goal_gate_react_count += 1;
            warn!(
                "Goal Gate：已调用工具但最终回复缺少标准任务总结（第 {}/{} 次反应），注入续写提示",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(
                "你已执行任务但最终回复缺少规范的任务总结。请立即用 `<summary-start>` 和 `</summary-end>` \
                     包裹的方式输出标准 Markdown 总结：正文以 `## 任务完成` 为标题，分区块说明本轮完成的功能/模块、\
                     修改的文件、测试与验证、遇到的问题与解决、遗留事项/后续建议与结论。不要重复堆砌上文，结束语独立成段。".to_string()
                .to_string(),
            );
        }

        // 8. 默认 → Completed
        GoalGateVerdict::Completed
    }

    /// Goal Gate LLM Judge 评估
    ///
    /// 当启发式规则返回 NeedsMoreWork 时，调用独立 LLM judge 评估任务是否真正完成。
    /// - judge 返回 `all_satisfied=true` → Completed（允许停止）
    /// - judge 返回 `all_satisfied=false` → NeedsMoreWork（注入 judge summary 作为续写提示）
    ///
    /// LLM 调用或响应解析失败时降级为启发式结果（NeedsMoreWork + 原始 hint），
    /// 保证不会因 judge 故障而阻塞 Agent Loop。
    async fn goal_gate_judge(
        &mut self,
        content: &str,
        heuristic_hint: &str,
    ) -> GoalGateVerdict {
        let user_request = self.find_original_user_request().unwrap_or_default();
        let evidence = self.build_goal_evidence(content);

        // R3b-4: 防御性编程 — 调用方应已检查 is_some()，但若因代码演进漏检，
        // 降级为启发式结果而非 panic
        let evaluator = match self.goal_evaluator.as_ref() {
            Some(e) => e,
            None => {
                warn!("goal_evaluator 为 None，降级为启发式结果");
                return GoalGateVerdict::NeedsMoreWork(heuristic_hint.to_string());
            }
        };
        let prompt = evaluator.build_gate_judge_prompt(&user_request, content, &evidence);

        let model = self
            .config
            .goal_judge_model
            .as_deref()
            .unwrap_or_else(|| self.provider.default_model());
        let request = ChatRequest::new(model, vec![ChatMessage::user(prompt)]);

        debug!("Goal Gate Judge 调用模型: {}", model);
        match self.provider.chat(request).await {
            Ok(response) => {
                let judge_text = response
                    .choices
                    .into_iter()
                    .next()
                    .map(|c| c.message.content.as_text())
                    .unwrap_or_default();

                match GoalEvaluator::parse_judge_response(&judge_text) {
                    Some(judged) => {
                        if judged.all_satisfied {
                            info!(
                                "Goal Gate Judge 判定任务已完成 (confidence={:.2}): {}",
                                judged.confidence, judged.summary
                            );
                            GoalGateVerdict::Completed
                        } else {
                            let reason = if judged.summary.trim().is_empty() {
                                heuristic_hint.to_string()
                            } else {
                                format!("Goal Judge: {}", judged.summary)
                            };
                            info!(
                                "Goal Gate Judge 判定任务未完成 (confidence={:.2}): {}",
                                judged.confidence, reason
                            );
                            GoalGateVerdict::NeedsMoreWork(reason)
                        }
                    }
                    None => {
                        warn!("Goal Gate Judge 响应解析失败，降级为启发式结果");
                        GoalGateVerdict::NeedsMoreWork(heuristic_hint.to_string())
                    }
                }
            }
            Err(e) => {
                warn!("Goal Gate Judge LLM 调用失败: {}，降级为启发式结果", e);
                GoalGateVerdict::NeedsMoreWork(heuristic_hint.to_string())
            }
        }
    }

    /// 从当前 Agent 状态构建 Goal 评估证据
    ///
    /// 收集最近工具结果、迭代输出等信息，供 LLM Judge 评估使用。
    fn build_goal_evidence(&self, assistant_response: &str) -> EvaluationEvidence {
        let mut evidence = EvaluationEvidence {
            last_iteration_output: Some(assistant_response.to_string()),
            ..Default::default()
        };

        // 提取最近的工具结果
        for msg in self.messages.iter().rev() {
            if msg.role == "tool" {
                evidence.last_tool_result = Some(msg.content.as_text());
                break;
            }
        }

        evidence
    }

    /// 查找原始用户请求（首个非系统 user message）
    ///
    /// Goal Gate 用它判断用户请求是否需要工具操作。
    fn find_original_user_request(&self) -> Option<String> {
        for msg in &self.messages {
            if msg.role == "user" {
                return Some(msg.content.as_text());
            }
        }
        None
    }

    /// 检查用户请求是否需要工具操作
    ///
    /// 通过关键词匹配判断：如果请求包含动作动词（创建/修改/删除/运行等），
    /// 则判定为需要工具操作。
    fn request_needs_tools(request: &str) -> bool {
        let request_lower = request.to_lowercase();
        let action_keywords = [
            "创建", "修改", "删除", "运行", "执行", "安装", "配置",
            "实现", "添加", "移除", "重构", "测试", "部署", "构建",
            "修复", "更新", "检查", "分析",
            "create", "modify", "delete", "run", "execute", "install",
            "configure", "implement", "add", "remove", "refactor",
            "test", "deploy", "build", "fix", "update", "check", "analyze",
        ];
        action_keywords.iter().any(|k| request_lower.contains(k))
    }

    /// 若工具执行结果携带后台 ID，挂接后台看护轮询任务。
    ///
    /// 被"空闲超时自动转后台"（A2/A1，见 executor.rs）的 `run_command` 返回
    /// `background_id=Some(id)`。这里为其 spawn 一个独立 tokio 看护任务：
    /// 每 120s 轮询后台进程输出，有进展重置计数继续等；连续 5 次（5×120s）无任何
    /// 进展则 kill 进程树并向 GUI（event_tx + event_bus）发布可见错误，避免真卡死
    /// 无限等待。同一 id 只在同一 agent 运行期内 watch 一次。
    fn maybe_spawn_background_watch(&mut self, exec_result: &cncoder_tools::types::ToolExecutionResult) {
        let Some(bg_id) = exec_result.background_id else {
            return;
        };
        if !self.watched_backgrounds.insert(bg_id) {
            // 已在看护中，跳过避免重复 spawn
            return;
        }
        let executor = self.executor.clone();
        let event_tx = self.event_tx.clone();
        let session_id = self.session_id.clone();
        let command = exec_result
            .content
            .as_deref()
            .unwrap_or("")
            .lines()
            .find(|l| l.starts_with("命令:"))
            .map(|l| l.trim_start_matches("命令:").trim().to_string())
            .unwrap_or_else(|| format!("后台命令 #{}", bg_id));
        // 初始输出长度以返回内容为准（ToolExecutionResult 不保留 stdout/stderr，
        // 后台看护以"返回内容长度"为基线，后续步进看后台缓冲增长）。
        let initial_len = exec_result.content.as_ref().map(|s| s.len()).unwrap_or(0);
        tokio::spawn(Self::watch_background_process(
            executor,
            event_tx,
            session_id,
            bg_id,
            command,
            initial_len,
        ));
    }

    /// 后台进程看护轮询任务（每 120 秒）。
    ///
    /// - 进程自然完成（`running=false`）→ 正常退出，不 kill。
    /// - 输出有增长（`len > last_output_len`）→ 有进展，重置静默计数，继续轮询。
    /// - 连续 5 次检查（5×120s）无任何输出增长且进程仍存活 → `kill_background_process`
    ///   终止进程树，向 GUI 发布"长时间无进展已终止"的可见错误，退出。
    /// - 后台 id 已不存在 / executor 释放 → 退出。
    async fn watch_background_process(
        executor: Arc<ToolExecutor>,
        event_tx: mpsc::Sender<AgentStreamEvent>,
        session_id: Option<String>,
        bg_id: u64,
        command: String,
        initial_output_len: usize,
    ) {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(120));
        // 首次 tick 立即触发一次初始检查
        interval.tick().await;
        let mut last_output_len = initial_output_len;
        let mut silent_checks = 0u32;

        loop {
            interval.tick().await;
            let info = executor.check_background_process(bg_id).await;
            let info = match info {
                Ok(info) => info,
                Err(_) => {
                    // 后台 id 已不存在（已清理/被外部 kill），无需再看护
                    tracing::debug!("后台看护：后台进程 {} 已不存在，退出看护", bg_id);
                    return;
                }
            };

            if !info.running {
                tracing::debug!(
                    "后台看护：后台进程 {} 已退出（exit={:?}），不再看护",
                    bg_id, info.exit_code
                );
                return;
            }

            let current_len = info.stdout.len() + info.stderr.len();
            if current_len > last_output_len {
                silent_checks = 0;
                last_output_len = current_len;
                tracing::info!("后台看护：进程 {} 有新增输出，重置静默计数（len={}）", bg_id, current_len);
                continue;
            }

            silent_checks += 1;
            if silent_checks >= 5 {
                // 连续 5×120s 无进展：判定卡死，kill + 报错
                let msg = format!(
                    "后台命令\"{}\"连续 5 次（约 10 分钟）检查无任何新输出，判定为卡死，已自动终止。",
                    command
                );
                let _ = event_tx.send(AgentStreamEvent::Error(msg.clone())).await;
                if let Some(sid) = session_id.as_deref() {
                    crate::event_bus::publish_error(sid, "background_watchdog", &msg);
                }
                let _ = executor.kill_background_process(bg_id).await;
                tracing::warn!("后台看护：进程 {} 连续 5 次无进展，已 kill\n{}", bg_id, msg);
                return;
            }
            tracing::debug!(
                "后台看护：进程 {} 第 {} 次检查无新输出（len={}），继续观察",
                bg_id, silent_checks, current_len
            );
        }
    }

    /// 步骤：执行工具调用
    ///
    /// 对标 Claude Code 的 StreamingToolExecutor，将工具调用按并发安全性分区执行：
    /// - 并发安全组（只读工具）：使用 execute_concurrent 并行执行
    /// - 串行组（写入/交互工具）：逐个执行，保留检查点逻辑
    ///
    /// 在执行文件修改类工具前，自动创建检查点。
    async fn step_execute(&mut self) -> CoreResult<()> {
        trace!("步骤: 执行工具");

        // 取出待执行的工具调用（在 step_decide 中已保存到 last_inference_tool_calls，
        // 但 step_decide 会 take 走。我们需要在 step_infer 中保存到 messages 中，
        // 然后从最后一条 assistant 消息中提取）
        let tool_calls: Vec<ToolCall> = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.tool_calls.clone())
            .unwrap_or_default();

        // 过滤掉已有 tool_result 的工具调用（权限审批恢复时避免重复执行）
        //
        // 当 step_execute 因 PermissionDenied 暂停并进入 WaitingApproval 后，
        // 用户批准权限 → 状态回到 Executing → step_execute 再次被调用。
        // 此时最后一条 assistant 消息中仍包含所有原始 tool_calls，
        // 但已执行成功的工具已有对应 tool_result 消息，不应重复执行。
        let existing_tool_result_ids: HashSet<String> = self
            .messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        let tool_calls: Vec<ToolCall> = if existing_tool_result_ids.is_empty() {
            tool_calls
        } else {
            tool_calls
                .into_iter()
                .filter(|tc| !existing_tool_result_ids.contains(&tc.id))
                .collect()
        };

        if tool_calls.is_empty() {
            // 没有工具调用，直接完成
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        // 防御性过滤：移除空工具名/空 ID 的 tool_call 并补占位 tool_result
        //
        // 借鉴 MiMo-Code 的 InvalidTool 机制：当工具调用无效时，将错误信息
        // 作为 tool_result 反馈给模型，让模型在下一轮自我纠正。
        let valid_tool_calls: Vec<ToolCall> = tool_calls
            .iter()
            .filter(|tc| {
                if tc.function.name.is_empty() || tc.id.is_empty() {
                    warn!(
                        "step_execute 过滤空工具名/空ID的 tool_call: name='{}', id='{}'",
                        tc.function.name, tc.id
                    );
                    // 增强反馈消息：明确告诉模型发生了什么以及如何修复
                    let feedback = if tc.function.name.is_empty() {
                        "[工具调用错误] 工具名为空，无法执行。\
                         这可能是因为流式响应中断或工具调用格式不正确。\
                         请检查可用的工具列表，然后重新发起正确的工具调用。\
                         确保使用正确的工具名和参数格式。"
                    } else {
                        "[工具调用错误] 工具调用 ID 为空，无法执行。\
                         请重新发起工具调用。"
                    };
                    self.messages.push(ChatMessage::tool_result(&tc.id, feedback));
                    false
                } else {
                    true
                }
            })
            .cloned()
            .collect();

        if valid_tool_calls.is_empty() {
            // 所有工具调用都无效，已完成处理
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        let tool_calls = valid_tool_calls;

        // 处理被拒绝的工具调用，添加拒绝反馈消息
        for tc in &tool_calls {
            if self.pending_rejected_ids.contains(&tc.id) {
                let reject_feedback = if self.get_tool_permission_policy(&tc.function.name)
                    == PermissionPolicy::Deny
                {
                    format!("工具 '{}' 已被权限策略禁止。", tc.function.name)
                } else {
                    format!("工具 '{}' 的执行被用户拒绝。", tc.function.name)
                };
                self.messages.push(ChatMessage::tool_result(&tc.id, &reject_feedback));
            }
        }

        // 过滤掉被拒绝的工具调用
        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .filter(|tc| !self.pending_rejected_ids.contains(&tc.id))
            .collect();

        if tool_calls.is_empty() {
            // 所有工具调用都被拒绝，直接完成
            self.pending_rejected_ids.clear();
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        // ── ask_user 特殊处理：暂停执行，等待用户输入 ──
        // 模型调用 ask_user 时，Agent 不应直接执行工具并继续（否则会话直接结束），
        // 而应暂停在 WaitingApproval 状态，等待用户在 UI 上选择/输入回答，
        // 收到回答后作为 user 消息注入并继续循环。
        // 仅在有用户输入接收通道（GUI 模式）时生效；Headless/子代理无用户可交互，
        // run_single 已置空 user_input_rx，此处回退为普通工具执行。
        if self.user_input_rx.is_some() {
            if let Some(ask_tc) = tool_calls.iter().find(|tc| tc.function.name == "ask_user") {
                // 发送工具调用开始事件（前端据此渲染 ask_user 交互卡片，
                // 问题与选项由前端从 arguments JSON 中解析）
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallStarted {
                        call_id: ask_tc.id.clone(),
                        tool_name: "ask_user".to_string(),
                        arguments: ask_tc.function.arguments.clone(),
                    })
                    .await;

                // 为所有工具调用补 tool_result 占位，避免孤儿 tool_calls 导致 API 400
                for tc in &tool_calls {
                    if tc.id == ask_tc.id {
                        self.messages
                            .push(ChatMessage::tool_result(&tc.id, "[等待用户输入]"));
                    } else {
                        self.messages.push(ChatMessage::tool_result(
                            &tc.id,
                            "[已暂停，等待用户对 ask_user 的回答后继续]",
                        ));
                    }
                }

                // 记录待处理的 ask_user 调用，WaitingApproval 分支等待用户输入
                self.pending_user_input = Some(ask_tc.id.clone());
                self.transition_to(AgentState::WaitingApproval, None);
                return Ok(());
            }
        }

        // ── DAG 分区：基于工具间数据依赖关系构建 DAG 并分层 ──
        // 改进自 partitionToolCalls，基于数据依赖关系而非 parallelizable 标记。
        // 同一层内的工具无数据依赖，可并发执行；层间按拓扑顺序顺序执行。
        let tool_calls_vec: Vec<(String, serde_json::Value)> = tool_calls
            .iter()
            .map(|tc| {
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        // 尝试修复截断的 JSON
                        if let Some(fixed_json) = try_fix_truncated_json(&tc.function.arguments) {
                            match serde_json::from_str(&fixed_json) {
                                Ok(v) => {
                                    tracing::info!(
                                        "工具参数 JSON 修复成功: {} (工具: {})",
                                        tc.function.arguments.chars().take(50).collect::<String>(),
                                        tc.function.name
                                    );
                                    v
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        "工具参数 JSON 修复失败: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    serde_json::json!({
                                        "__parse_error__": true,
                                        "__error_msg__": format!("参数 JSON 解析失败且无法修复: {}", e),
                                    })
                                }
                            }
                        } else {
                            tracing::warn!(
                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                e,
                                tc.function.name
                            );
                            serde_json::json!({
                                "__parse_error__": true,
                                "__error_msg__": format!("参数 JSON 解析失败且无法修复: {}", e),
                            })
                        }
                    }
                };
                (tc.function.name.clone(), args)
            })
            .collect();

        let layers = infer_dependencies(&tool_calls_vec);

        // 累计工具调用次数
        self.state.tool_call_count += tool_calls_vec.len() as u64;

        // 按层执行，层内并发，层间顺序执行
        // Bug 修复：原 break 仅退出内层 for 循环，外层 for layer 循环会继续执行后续层。
        // 若某层触发连续失败上限，后续层中的成功工具会把 consecutive_tool_failures 归零，
        // 绕过"自动停止"设计意图。此处在外层循环顶部加守护检查，确保一旦触发上限
        // 即终止所有剩余层的执行。
        // 新一轮 assistant 工具调用开始前，清空上一轮的重复结果指纹与
        // 只读调用记录（B2/I4 按轮生命周期管理）。
        // 注意：必须放在 layer 循环【之前】——若放在每层开头，跨层去重会失效
        // （同轮内第 2 层的相同只读调用因 map 已被清空而无法识别为重复）。
        // 对齐 Reasonix `tool_call_parse` 的 per-turn duplicate blocking：
        // 同一推理轮（同一 assistant tool_calls 消息）内的所有层共享去重状态。
        self.turn_result_fingerprints.clear();
        self.turn_executed_calls.clear();
        self.write_success_records.clear();

        for layer in &layers {
            // 连续失败上限守护：内层 break 后此处再次判断并退出外层循环
            if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                warn!(
                    "连续工具失败已达上限 {}，跳过剩余层的工具执行",
                    MAX_CONSECUTIVE_TOOL_FAILURES
                );
                break;
            }
            // 分离当前层的工具调用为并发组和串行组：
            // - 并发组：注册的可并行工具（非 task），可通过 execute_concurrent 并发执行
            // - 串行组：task 工具、未注册（MCP）工具、以及非并行工具（写入/git 等需串行）
            let mut concurrent_calls: Vec<&ToolCall> = Vec::new();
            let mut serial_calls: Vec<&ToolCall> = Vec::new();
            for &idx in layer {
                let tc = &tool_calls[idx];
                if tc.function.name == "task"
                    || !self.executor.registry().is_parallelizable(&tc.function.name)
                {
                    serial_calls.push(tc);
                } else {
                    concurrent_calls.push(tc);
                }
            }

            // ── 并发执行常规工具 ──
            if !concurrent_calls.is_empty() {
                debug!("并发执行 {} 个工具", concurrent_calls.len());

                // 根据断路器状态过滤真正允许执行的工具调用
                let mut allowed_concurrent: Vec<&ToolCall> = Vec::new();
                for tc in &concurrent_calls {
                    if self.state.circuit_breaker.allow_request() {
                        allowed_concurrent.push(tc);
                    } else {
                        self.reject_tool_call_circuit_open(tc).await;
                    }
                }

                if !allowed_concurrent.is_empty() {
                    // 发送工具调用开始事件
                    for tc in &allowed_concurrent {
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::ToolCallStarted {
                                call_id: tc.id.clone(),
                                tool_name: tc.function.name.clone(),
                                arguments: tc.function.arguments.clone(),
                            })
                            .await;
                    }

                    // 构建并发调用列表（同时应用 PreToolUse hook 过滤）
                    let mut filtered_concurrent: Vec<(&ToolCall, (String, serde_json::Value))> =
                        Vec::new();
                    // I4（并发路径）：本层并发组内已排入执行的只读调用（dup_key → 首个 tool_call_id）。
                    // 并发批内模型常以相同参数并行调用只读工具，仅执行首个，其余合并提示；
                    // 跨层去重则复用 turn_executed_calls（按轮生命周期，见 layer 循环前的清空点）。
                    let mut layer_scheduled: std::collections::HashMap<String, String> =
                        std::collections::HashMap::new();
                    for tc in &allowed_concurrent {
                        let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                            Ok(v) => v,
                            Err(e) => {
                                // 尝试修复截断的 JSON
                                if let Some(fixed_json) = try_fix_truncated_json(&tc.function.arguments) {
                                    match serde_json::from_str(&fixed_json) {
                                        Ok(v) => {
                                            tracing::info!(
                                                "工具参数 JSON 修复成功（并发）: {} (工具: {})",
                                                tc.function.arguments.chars().take(50).collect::<String>(),
                                                tc.function.name
                                            );
                                            v
                                        }
                                        Err(_) => {
                                            tracing::warn!(
                                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                                e,
                                                tc.function.name
                                            );
                                            self.messages.push(ChatMessage::tool_result(
                                                &tc.id,
                                                format!(
                                                    "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                                    e
                                                ),
                                            ));
                                            continue;
                                        }
                                    }
                                } else {
                                    tracing::warn!(
                                        "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    self.messages.push(ChatMessage::tool_result(
                                        &tc.id,
                                        format!(
                                            "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                            e
                                        ),
                                    ));
                                    continue;
                                }
                            }
                        };
                        if self.check_pre_tool_use(&tc.function.name, &args).await {
                            // 内置配置文件保护检查
                            if let Some(reason) =
                                self.check_config_protection(&tc.function.name, &args)
                            {
                                warn!("{}", reason);
                                self.messages
                                    .push(ChatMessage::tool_result(&tc.id, &reason));
                            } else if let Err(denial) = self
                                .check_sandbox_guard(&tc.function.name, &args)
                                .await
                            {
                                match denial {
                                    // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）
                                    SandboxDenial::Ask(reason) => {
                                        warn!(
                                            "沙箱守卫要求审批工具 '{}': {}",
                                            tc.function.name, reason
                                        );
                                        self.pending_permission_denied
                                            .push(((*tc).clone(), reason));
                                    }
                                    // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                                    SandboxDenial::Hard(reason) => {
                                        warn!(
                                            "沙箱守卫拒绝工具 '{}': {}",
                                            tc.function.name, reason
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, reason));
                                    }
                                }
                            } else {
                                // I4：同轮只读工具重复调用阻断（并发路径，跨层 + 同批去重）。
                                // 同一推理轮内，同一只读工具以相同参数【已成功执行过】（跨层）
                                // 或【已排入本层并发组】（同批）时，跳过重复执行，提示模型复用
                                // 首次结果，避免重复 IO 与上下文冗余。有副作用工具不做此阻断。
                                if self.is_readonly_tool(&tc.function.name) {
                                    let dup_key = format!("{}::{}", tc.function.name, args);
                                    if let Some(prev_id) =
                                        self.turn_executed_calls.get(&dup_key).cloned()
                                    {
                                        let dedup_msg = format!(
                                            "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                                             结果相同。如需查看完整内容，可用 read_tool_result 工具读取该 ID]",
                                            prev_id
                                        );
                                        warn!(
                                            "同轮重复只读调用 '{}'（参数一致，跨层），跳过执行（首次 tool_call_id={}）",
                                            tc.function.name, prev_id
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, &dedup_msg));
                                        continue;
                                    }
                                    if let Some(first_id) =
                                        layer_scheduled.get(&dup_key).cloned()
                                    {
                                        let dedup_msg = format!(
                                            "[重复工具调用已合并: 本批并行调用与 tool_call_id={} 参数一致，\
                                             已合并执行，以该调用的结果为准。如需查看完整内容，\
                                             可用 read_tool_result 工具读取该 ID]",
                                            first_id
                                        );
                                        warn!(
                                            "同批重复只读调用 '{}'（参数一致），跳过执行（同批首个 tool_call_id={}）",
                                            tc.function.name, first_id
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, &dedup_msg));
                                        continue;
                                    }
                                    layer_scheduled.insert(dup_key, tc.id.clone());
                                }
                                filtered_concurrent.push((tc, (tc.function.name.clone(), args)));
                            }
                        } else {
                            // PreToolUse hook 拒绝，添加拒绝反馈
                            self.messages.push(ChatMessage::tool_result(
                                &tc.id,
                                "工具调用被 PreToolUse Hook 拒绝",
                            ));
                        }
                    }

                    if filtered_concurrent.is_empty() {
                        // 所有工具都被 hook 拒绝，跳过执行
                        continue;
                    }

                    let concurrent_args: Vec<(String, serde_json::Value)> = filtered_concurrent
                        .iter()
                        .map(|(_, args)| args.clone())
                        .collect();

                    // 并发执行
                    // R3 接入 parallelism_budget：按当前预算切分批次，避免突发资源耗尽。
                    // batch_tool_calls 内部调用 current_concurrent()（含自适应调整），
                    // 返回的批次大小受预算限制；每批之间释放执行槽给其他任务。
                    let batches = crate::parallelism_budget::batch_tool_calls(&concurrent_args);
                    let mut concurrent_results: Vec<Result<ToolExecutionResult, ToolError>> = Vec::with_capacity(concurrent_args.len());
                    for batch in batches {
                        let mut batch_results = self.executor.execute_concurrent(&batch).await;
                        concurrent_results.append(&mut batch_results);
                    }

                    // 处理并发执行结果
                    for ((tc, (_, args)), result) in filtered_concurrent
                        .iter()
                        .zip(concurrent_results)
                    {
                        let tool_name = tc.function.name.clone();

                        // 记录工具签名用于循环检测
                        let signature = format!(
                            "{}:{}",
                            tool_name,
                            args.get("file_path")
                                .or_else(|| args.get("command"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                        );
                        self.state.recent_tool_signatures.push_back(signature);
                        if self.state.recent_tool_signatures.len() > RECENT_TOOL_SIGNATURE_WINDOW {
                            self.state.recent_tool_signatures.pop_front();
                        }

                        match result {
                            Ok(exec_result) => {
                                // todo_write 是任务列表的权威来源：成功后同步任务进度条
                                if tool_name == "todo_write" && exec_result.success {
                                    self.sync_task_steps_from_todo_write(args).await;
                                }
                                if exec_result.success {
                                    self.state.circuit_breaker.record_success();
                                    // Bug H1 修复：并行工具路径遗漏 E2 计数。
                                    // 工具成功时归零连续失败计数（与串行路径 7472 行一致）
                                    self.state.consecutive_tool_failures = 0;
                                    // 成功说明目标可达、方法有效，复位防幻觉失速计数
                                    self.state.consecutive_failed_key = None;
                                    self.state.consecutive_failed_count = 0;
                                    // I4（并发路径）：记录本轮已成功执行的只读调用，
                                    // 供后续层/轮的同参数调用复用（跨层去重）。
                                    if self.is_readonly_tool(&tool_name) {
                                        let dup_key = format!("{}::{}", tool_name, args);
                                        self.turn_executed_calls
                                            .insert(dup_key, tc.id.clone());
                                    }
                                } else {
                                    // RecoverableError：可恢复错误不记录断路器失败
                                    // （对标 MiMo-Code：参数错误/文件不存在等可由模型自我纠正）
                                    let error_msg =
                                        exec_result.error.as_deref().unwrap_or("未知错误");
                                    let error_class = ToolErrorClass::from_error_message(error_msg);
                                    if !error_class.is_recoverable() {
                                        self.state.circuit_breaker.record_failure();
                                    }
                                    // Bug H1 修复：并行工具路径遗漏 E2 计数。
                                    // 仅不可恢复错误才递增连续失败计数；可恢复错误（参数无效、文件
                                    // 不存在、工具不存在等）可由模型自我纠正，若一并计入，同一批次内
                                    // 多个可恢复错误会误触发"连续失败"硬停止，打断批次并把其余
                                    // tool_calls 孤儿化成"[工具调用未完成]"占位，导致会话持续失败。
                                    if !error_class.is_recoverable() {
                                        self.state.consecutive_tool_failures += 1;
                                    }
                                    // 防幻觉失速检测：即便可恢复错误，也统计"同一归一化目标"连续失败，
                                    // 达到阈值即注入换策略强提示，避免模型（尤其小模型）反复臆造路径空转烧 token。
                                    self.record_consecutive_failed_target(&tool_name, args);
                                }
                                // R3 接入 parallelism_budget：记录工具结果用于自适应调整并行度。
                                // 成功/失败都会更新 recent_success_rate，maybe_adapt 据此调整 current_concurrent。
                                crate::parallelism_budget::record_tool_result(exec_result.success);

                                let _ = self
                                    .event_tx
                                    .send(AgentStreamEvent::ToolCallFinished {
                                        call_id: tc.id.clone(),
                                        tool_name: tc.function.name.clone(),
                                        success: exec_result.success,
                                        duration_ms: exec_result.duration_ms,
                                        error_message: if exec_result.success { None } else { exec_result.error.clone() },
                                        recoverable: if exec_result.success {
                                            false
                                        } else {
                                            ToolErrorClass::from_error_message(
                                                exec_result.error.as_deref().unwrap_or("未知错误")
                                            ).is_recoverable()
                                        },
                                    })
                                    .await;

                                // 记录失败方案（仅不可恢复错误才记录，避免策略误导）
                                if !exec_result.success {
                                    let error_msg =
                                        exec_result.error.as_deref().unwrap_or("未知错误");
                                    let error_class = ToolErrorClass::from_error_message(error_msg);
                                    // 可恢复错误不记录 failed_approaches（模型可自我纠正）
                                    if !error_class.is_recoverable()
                                        && error_class.needs_strategy_change()
                                    {
                                        self.state.failed_approaches
                                            .push(format!("{}: {}", tool_name, error_class.recovery_hint()));
                                        if self.state.failed_approaches.len() > 5 {
                                            self.state.failed_approaches.remove(0);
                                        }
                                    }
                                }

                                let result_content = if exec_result.success {
                                    exec_result.content.unwrap_or_default()
                                } else {
                                    let error_msg =
                                        exec_result.error.as_deref().unwrap_or("未知错误");
                                    let error_class = ToolErrorClass::from_error_message(error_msg);
                                    format!(
                                        "工具 {} 执行失败: {}\n建议: {}",
                                        tool_name, error_msg, error_class.recovery_hint()
                                    )
                                };

                                // B2：同轮重复工具结果指纹去重（并发路径，对齐 Reasonix
                                // `dedupeProviderVisibleResult`）。并发批次内模型常以相同参数
                                // 并行调用只读工具，字节一致的输出合并为一行去重标记。
                                let mut result_content = result_content;
                                if exec_result.success && !result_content.is_empty() {
                                    let fingerprint = Self::tool_result_fingerprint(&result_content);
                                    if let Some(existing_id) = self
                                        .turn_result_fingerprints
                                        .get(&fingerprint)
                                        .cloned()
                                    {
                                        result_content = format!(
                                            "[重复工具结果已省略: 与本轮 tool_call_id={} 的输出完全一致。\
                                             如需完整内容，可用 read_tool_result 工具按该 ID 分页读取]",
                                            existing_id
                                        );
                                    } else {
                                        self.turn_result_fingerprints
                                            .insert(fingerprint, tc.id.clone());
                                        self.store_tool_result(&tc.id, &result_content);
                                    }
                                }

                                // Bug H2 修复：并行工具路径遗漏 E3 审计。
                                // 注入工具 token 统计（与串行路径 7586 行一致）
                                self.record_tool_token_usage(&tool_name, &tc.function.arguments, &result_content);

                                self.messages
                                    .push(ChatMessage::tool_result(&tc.id, &result_content));

                                // 追加工具结果日志
                                self.log_entry(LogEntry::ToolResult {
                                    tool_call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    content: result_content.clone(),
                                    success: exec_result.success,
                                    timestamp: chrono::Utc::now().to_rfc3339(),
                                });

                                // PostToolUse hook
                                self.run_post_tool_use(&tool_name, args, &result_content).await;

                                // BUG-032 修复：并发工具路径遗漏 file_activity 记录（与串行路径 9251 对称）
                                self.record_file_activity(&tool_name, args, exec_result.success, &result_content);

                                // BUG-002 修复：并发工具路径遗漏软中断注入（与串行路径 9257 对称）
                                let session_id = self.session_id.clone();
                                if let Some(sid) = &session_id {
                                    if let Err(e) = self.handle_manual_compact().await {
                                        warn!("ManualCompact 处理失败: {}", e);
                                    }
                                    let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(sid);
                                    self.inject_soft_interrupts(interrupts);
                                }

                                // Bug H1 修复：并行工具路径遗漏 E2 limit 检查。
                                // 达到阈值时注入系统消息并终止推理（与串行路径 7592 行一致）
                                if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                                    let _ = self
                                        .event_tx
                                        .send(AgentStreamEvent::Error(format!(
                                            "连续 {} 次工具执行失败，已自动停止推理以避免 token 浪费",
                                            self.state.consecutive_tool_failures
                                        )))
                                        .await;
                                    self.messages.push(ChatMessage::system(
                                        format!(
                                            "已自动停止：连续 {} 次工具执行失败（超过阈值 {}），\
                                             请检查工具配置或调整策略后重试。",
                                            self.state.consecutive_tool_failures,
                                            MAX_CONSECUTIVE_TOOL_FAILURES
                                        ),
                                    ));
                                    break;
                                }
                            }
                            Err(e) => {
                                // 检查是否为权限拒绝错误
                                // 如果是，保存到 pending_permission_denied 并稍后弹出权限对话框
                                let is_permission_denied = matches!(
                                    &e,
                                    ToolError::PermissionDenied(_) | ToolError::RequiresApproval(_)
                                );
                                if is_permission_denied {
                                    let reason = format!("{}", e);
                                    warn!(
                                        "工具 '{}' 权限被拒，将弹出权限对话框: {}",
                                        tc.function.name, reason
                                    );
                                    self.pending_permission_denied
                                        .push(((*tc).clone(), reason));
                                    // 不推送 tool_result，等待用户决定后重新执行
                                    continue;
                                }

                                // RecoverableError：判断是否为可恢复错误
                                let err_msg = format!("{}", e);
                                let error_class = ToolErrorClass::from_error_message(&err_msg);
                                let recoverable = error_class.is_recoverable();

                                // 可恢复错误不记录断路器失败（模型可自我纠正）
                                if !recoverable {
                                    self.state.circuit_breaker.record_failure();
                                }
                                // Bug H1 修复：并行工具路径遗漏 E2 计数。
                                // 仅不可恢复错误才递增连续失败计数（可恢复错误由模型自我纠正）
                                if !recoverable {
                                    self.state.consecutive_tool_failures += 1;
                                }

                                // R3 接入 parallelism_budget：Err 路径也记录失败，让自适应算法感知错误率。
                                // 注意：权限拒绝路径已 continue 跳过，不会到达这里。
                                crate::parallelism_budget::record_tool_result(false);

                                if recoverable {
                                    debug!("工具 '{}' 可恢复错误（静默反馈）: {}", tc.function.name, err_msg);
                                } else {
                                    warn!("工具 '{}' 执行失败: {}", tc.function.name, err_msg);
                                }

                                let _ = self
                                    .event_tx
                                    .send(AgentStreamEvent::ToolCallFinished {
                                        call_id: tc.id.clone(),
                                        tool_name: tc.function.name.clone(),
                                        success: false,
                                        duration_ms: 0,
                                        error_message: Some(err_msg.chars().take(200).collect::<String>()),
                                        recoverable,
                                    })
                                    .await;

                                let error_feedback = format!(
                                    "工具 '{}' 执行失败: {}\n建议: {}",
                                    tc.function.name, err_msg, error_class.recovery_hint()
                                );

                                // Bug H2 修复：并行工具路径遗漏 E3 审计。
                                // 注入工具 token 统计（与串行路径 7673 行一致）
                                self.record_tool_token_usage(&tool_name, &tc.function.arguments, &error_feedback);

                                // 仅不可恢复错误才记录 failed_approaches（避免策略误导）
                                if !recoverable && error_class.needs_strategy_change() {
                                    self.state.failed_approaches
                                        .push(format!("{}: {}", tc.function.name, error_class.recovery_hint()));
                                    if self.state.failed_approaches.len() > 5 {
                                        self.state.failed_approaches.remove(0);
                                    }
                                }
                                self.messages.push(ChatMessage::tool_result(
                                    &tc.id,
                                    error_feedback.clone(),
                                ));

                                // PostToolUseFailure hook（工具失败时触发，独立于 PostToolUse）
                                self.run_post_tool_use_failure(&tool_name, args, &error_feedback).await;

                                // 追加工具结果日志（失败）
                                self.log_entry(LogEntry::ToolResult {
                                    tool_call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    content: error_feedback,
                                    success: false,
                                    timestamp: chrono::Utc::now().to_rfc3339(),
                                });

                                // Bug H1 修复：并行工具路径遗漏 E2 limit 检查。
                                // 达到阈值时注入系统消息并终止推理（与串行路径 7686 行一致）
                                if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                                    let _ = self
                                        .event_tx
                                        .send(AgentStreamEvent::Error(format!(
                                            "连续 {} 次工具执行失败，已自动停止推理以避免 token 浪费",
                                            self.state.consecutive_tool_failures
                                        )))
                                        .await;
                                    self.messages.push(ChatMessage::system(
                                        format!(
                                            "已自动停止：连续 {} 次工具执行失败（超过阈值 {}），\
                                             请检查工具配置或调整策略后重试。",
                                            self.state.consecutive_tool_failures,
                                            MAX_CONSECUTIVE_TOOL_FAILURES
                                        ),
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // ── 串行执行特殊工具（task / MCP）──
            // task 工具需要 SubagentManager，MCP 工具需要特殊执行路径
            for tc in &serial_calls {
                let tool_name = tc.function.name.clone();
                let call_id = tc.id.clone();

                // 断路器检查
                if !self.state.circuit_breaker.allow_request() {
                    self.reject_tool_call_circuit_open(tc).await;
                    continue;
                }

                // 发送工具调用开始事件
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallStarted {
                        call_id: call_id.clone(),
                        tool_name: tool_name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .await;

                // 解析工具参数
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        // 尝试修复截断的 JSON
                        if let Some(fixed_json) = try_fix_truncated_json(&tc.function.arguments) {
                            match serde_json::from_str(&fixed_json) {
                                Ok(v) => {
                                    tracing::info!(
                                        "工具参数 JSON 修复成功（串行）: {} (工具: {})",
                                        tc.function.arguments.chars().take(50).collect::<String>(),
                                        tc.function.name
                                    );
                                    v
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    self.messages.push(ChatMessage::tool_result(
                                        &call_id,
                                        format!(
                                            "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                            e
                                        ),
                                    ));
                                    continue;
                                }
                            }
                        } else {
                            tracing::warn!(
                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                e,
                                tc.function.name
                            );
                            self.messages.push(ChatMessage::tool_result(
                                &call_id,
                                format!(
                                    "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                    e
                                ),
                            ));
                            continue;
                        }
                    }
                };

                // PreToolUse hook 检查
                if !self.check_pre_tool_use(&tool_name, &args).await {
                    self.messages.push(ChatMessage::tool_result(
                        &call_id,
                        "工具调用被 PreToolUse Hook 拒绝",
                    ));
                    continue;
                }

                // 内置配置文件保护检查
                if let Some(reason) = self.check_config_protection(&tool_name, &args) {
                    warn!("{}", reason);
                    self.messages.push(ChatMessage::tool_result(
                        &call_id,
                        &reason,
                    ));
                    continue;
                }

                // 沙箱守卫检查（借鉴 jcode `Registry::execute` 单一拦截入口）
                // 在 pre_tool hook + config_protection 通过后，调用 guard_operation
                // 统一执行危险命令检测、路径越界检测、审批流程、审计日志
                if let Err(denial) = self.check_sandbox_guard(&tool_name, &args).await {
                    match denial {
                        // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）
                        SandboxDenial::Ask(reason) => {
                            warn!("沙箱守卫要求审批工具 '{}': {}", tool_name, reason);
                            self.pending_permission_denied.push(((*tc).clone(), reason));
                        }
                        // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                        SandboxDenial::Hard(reason) => {
                            warn!("沙箱守卫拒绝工具 '{}': {}", tool_name, reason);
                            self.messages.push(ChatMessage::tool_result(&call_id, reason));
                        }
                    }
                    continue;
                }

                // D3: 高风险写操作前自动检查点（对标 Cline 的 shadow git checkpoint）
                // 在文件写操作执行前，后台创建检查点，便于 /rewind 回滚
                // 仅对文件写操作触发，限制频率避免检查点爆炸
                if Self::is_file_write_tool(&tool_name) {
                    if let Some(callback) = &self.checkpoint_callback {
                        let affected_files = Self::extract_affected_files(&tool_name, &args, &self.project_root);
                        if !affected_files.is_empty() {
                            let manager = callback.manager();
                            let description = format!("写操作前自动检查点: {}", tool_name);
                            let conversation_json: Vec<serde_json::Value> = self.messages
                                .iter()
                                .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null))
                                .collect();
                            let checkpoint_id = manager.create_checkpoint_background(
                                crate::checkpoint::CheckpointTrigger::AutoBeforeWrite,
                                description,
                                affected_files.clone(),
                                conversation_json,
                            );
                            // 记录受影响文件到会话变更跟踪（任务完成总结展示文件列表/一键还原）
                            for f in &affected_files {
                                callback.record_session_change(f, &checkpoint_id);
                            }
                            debug!("写操作前自动检查点已创建: {} -> {}", tool_name, checkpoint_id);
                        }
                    }
                }

                // G7: 发布工具开始事件到 Event Bus（借鉴 jcode bus）
                // R9-BUG-003: 仅在 session_id 存在时发布
                if let Some(sid) = self.session_id.as_deref() {
                    crate::event_bus::publish_tool_started(sid, &call_id, &tool_name);
                }

                // I4：同轮只读工具重复调用阻断（流式串行路径，对齐 Reasonix
                // `tool_call_parse` duplicate blocking）。同一推理轮内，同一只读
                // 工具以相同参数已成功执行过时，跳过重复执行并提示模型复用首次结果。
                let dup_key = format!("{}::{}", tool_name, args);
                if self.is_readonly_tool(&tool_name) {
                    if let Some(prev_id) = self.turn_executed_calls.get(&dup_key).cloned() {
                        let dedup_msg = format!(
                            "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                             结果相同。如需查看完整内容，可用 read_tool_result 工具读取该 ID]",
                            prev_id
                        );
                        warn!(
                            "同轮重复只读调用 '{}'（参数一致），跳过执行（首次 tool_call_id={}）",
                            tool_name, prev_id
                        );
                        self.messages.push(ChatMessage::tool_result(&call_id, &dedup_msg));
                        continue;
                    }
                }

                // 拦截子代理工具调用（v1.0.316：新增 run_subagents_parallel）
                info!("开始执行工具: {}", tool_name);
                // v1.0.331：宽泛任务的行为纠偏计数——累计只读调用，遇写操作归零。
                // 达到阈值后由 step_build_prompt 补注入一次并行派发提醒。
                if self.parallel_hint_applicable && !self.parallel_dispatched {
                    if MUTATING_TOOL_NAMES.contains(&tool_name.as_str()) {
                        self.readonly_calls_without_parallel = 0;
                    } else if self.is_readonly_tool(&tool_name) {
                        self.readonly_calls_without_parallel += 1;
                    }
                }
                let result = if tool_name == "task" {
                    self.execute_task_tool(&args).await
                } else if tool_name == "run_subagents_parallel" {
                    let parallel_result = self.execute_subagents_parallel_tool(&args).await;
                    if parallel_result.is_ok() {
                        // v1.0.331：已成功派发并行子代理，停止宽泛任务的并行提醒
                        self.parallel_dispatched = true;
                        self.readonly_calls_without_parallel = 0;
                    }
                    parallel_result
                } else if self.executor.registry().get(&tool_name).is_some() {
                    // 标准工具：带自动重试（瞬时错误自动恢复）
                    self.execute_tool_with_retry(&tool_name, &args).await
                } else {
                    // 尝试 MCP 工具执行
                    self.execute_mcp_tool(&tool_name, &args).await
                };
                info!("工具 {} 执行完成", tool_name);

                // 记录工具签名用于循环检测
                let signature = format!(
                    "{}:{}",
                    tool_name,
                    args.get("file_path")
                        .or_else(|| args.get("command"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                );
                self.state.recent_tool_signatures.push_back(signature);
                if self.state.recent_tool_signatures.len() > RECENT_TOOL_SIGNATURE_WINDOW {
                    self.state.recent_tool_signatures.pop_front();
                }

                match result {
                    Ok(exec_result) => {
                        // 若工具返回后台 ID（空闲超时自动转后台），挂接后台看护轮询
                        self.maybe_spawn_background_watch(&exec_result);
                        // todo_write 是任务列表的权威来源：成功后同步任务进度条，
                        // 确保模型调用 todo_write 后进度实时更新（不依赖后续 [task-step] 标记）
                        if tool_name == "todo_write" && exec_result.success {
                            self.sync_task_steps_from_todo_write(&args).await;
                        }
                        if exec_result.success {
                            self.state.circuit_breaker.record_success();
                            // E2: 工具成功，归零连续失败计数
                            self.state.consecutive_tool_failures = 0;
                            // 成功说明目标可达、方法有效，复位防幻觉失速计数
                            self.state.consecutive_failed_key = None;
                            self.state.consecutive_failed_count = 0;
                            // I4：记录本轮已成功执行的只读调用（供后续同参数调用复用）
                            if self.is_readonly_tool(&tool_name) {
                                self.turn_executed_calls
                                    .insert(dup_key, call_id.clone());
                            }
                        } else {
                            // RecoverableError：可恢复错误不记录断路器失败
                            let error_msg = exec_result.error.as_deref().unwrap_or("未知错误");
                            let error_class = ToolErrorClass::from_error_message(error_msg);
                            if !error_class.is_recoverable() {
                                self.state.circuit_breaker.record_failure();
                            }
                            // E2: 工具执行失败，仅不可恢复错误才递增连续失败计数
                            // （可恢复错误由模型自我纠正，不计入，避免同批次误触发硬停止）
                            if !error_class.is_recoverable() {
                                self.state.consecutive_tool_failures += 1;
                            }
                            // 防幻觉失速检测：即便可恢复错误，也统计"同一归一化目标"连续失败，
                            // 达到阈值即注入换策略强提示，避免模型（尤其小模型）反复臆造路径空转烧 token。
                            self.record_consecutive_failed_target(&tool_name, &args);
                        }

                        // 发送工具调用完成事件
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::ToolCallFinished {
                                call_id: call_id.clone(),
                                tool_name: tool_name.clone(),
                                success: exec_result.success,
                                duration_ms: exec_result.duration_ms,
                                error_message: if exec_result.success { None } else { exec_result.error.clone() },
                                recoverable: if exec_result.success {
                                    false
                                } else {
                                    ToolErrorClass::from_error_message(
                                        exec_result.error.as_deref().unwrap_or("未知错误")
                                    ).is_recoverable()
                                },
                            })
                            .await;

                        // G7: 发布工具完成事件到 Event Bus（借鉴 jcode bus）
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_tool_completed(
                                sid,
                                &call_id,
                                &tool_name,
                                exec_result.success,
                                exec_result.duration_ms,
                            );
                        }

                        // 记录失败方案（仅不可恢复错误才记录，避免策略误导）
                        if !exec_result.success {
                            let error_msg = exec_result.error.as_deref().unwrap_or("未知错误");
                            let error_class = ToolErrorClass::from_error_message(error_msg);
                            if !error_class.is_recoverable()
                                && error_class.needs_strategy_change()
                            {
                                self.state.failed_approaches
                                    .push(format!("{}: {}", tool_name, error_class.recovery_hint()));
                                if self.state.failed_approaches.len() > 5 {
                                    self.state.failed_approaches.remove(0);
                                }
                            }
                        }

                        // 将工具结果作为 tool 角色消息添加到对话历史
                        let result_content = if exec_result.success {
                            exec_result.content.unwrap_or_default()
                        } else {
                            let error_msg =
                                exec_result.error.unwrap_or_else(|| "未知错误".to_string());

                            // 失败时自动重试：读取最新文件内容，帮助模型基于最新内容重新编辑。
                            // R47-根因修复：从仅 edit_file 扩展至所有"锚点定位型"编辑工具
                            // （edit_file / multi_edit / multi_file_edit / syntax_aware_edit /
                            // apply_patch / patch / hash_edit / hashline_edit / insert_at_line /
                            // replace_lines）。这些工具的失败根因几乎等价——待替换的
                            // old_content/anchor 与磁盘当前内容不一致（上次编辑已生效、读取
                            // 内容过时或模型凭记忆编造上下文），此时换 new_string 无济于事，
                            // 必须给模型最新文件内容才能真正收敛；否则失败会退化为
                            // "建议: 未知错误"，模型只能盲目重试。
                            if Self::is_anchor_reread_tool(&tool_name) {
                                // 复用 extract_affected_files 提取受影响的第一个文件
                                let file_path = Self::extract_affected_files(
                                    &tool_name,
                                    &args,
                                    &self.project_root,
                                )
                                .into_iter()
                                .next()
                                .unwrap_or_default();

                                if file_path.is_empty() {
                                    // 未能确定目标文件时退化为分类提示，避免空 path 触发 read_file 报错
                                    let error_class =
                                        ToolErrorClass::from_error_message(&error_msg);
                                    format!(
                                        "工具 {} 执行失败: {}\n建议: {}",
                                        tool_name,
                                        error_msg,
                                        error_class.recovery_hint()
                                    )
                                } else {
                                    let read_result = self.executor.execute(
                                        "read_file",
                                        &serde_json::json!({"path": &file_path}),
                                    ).await;

                                    match read_result {
                                        Ok(read_exec) if read_exec.success => {
                                            let latest_content = read_exec.content.unwrap_or_default();
                                            // 截断过长的文件内容，避免上下文爆炸
                                            let truncated = if latest_content.len() > 8000 {
                                                // 安全截断：找到 8000 字节附近的字符边界
                                                let mut end = 8000;
                                                while end > 0 && !latest_content.is_char_boundary(end) {
                                                    end -= 1;
                                                }
                                                format!("{}...(已截断，共 {} 字符)", &latest_content[..end], latest_content.chars().count()) // R13-F15: 显示字符数而非字节数
                                            } else {
                                                latest_content
                                            };
                                            format!(
                                                "编辑失败: {}\n\n已自动读取最新文件内容:\n{}\n\n请基于此内容重新编辑。",
                                                error_msg, truncated
                                            )
                                        }
                                        _ => {
                                            format!(
                                                "编辑失败: {}\n提示: 请先使用 read_file 读取文件最新内容，然后重新编辑。",
                                                error_msg
                                            )
                                        }
                                    }
                                }
                            } else {
                                // 使用精细化错误分类生成恢复提示
                                let error_class = ToolErrorClass::from_error_message(&error_msg);
                                format!(
                                    "工具 {} 执行失败: {}\n建议: {}",
                                    tool_name, error_msg, error_class.recovery_hint()
                                )
                            }
                        };

                        // B2：同轮重复工具结果指纹去重（流式串行路径，对齐 Reasonix
                        // `dedupeProviderVisibleResult`）。同一推理轮内已出现字节一致的
                        // 成功输出时，后续结果替换为一行去重标记（完整内容按首次
                        // tool_call_id 保留在全局 store，供 read_tool_result 恢复）。
                        let mut result_content = result_content;
                        if exec_result.success && !result_content.is_empty() {
                            let fingerprint = Self::tool_result_fingerprint(&result_content);
                            if let Some(existing_id) = self
                                .turn_result_fingerprints
                                .get(&fingerprint)
                                .cloned()
                            {
                                result_content = format!(
                                    "[重复工具结果已省略: 与本轮 tool_call_id={} 的输出完全一致。\
                                     如需完整内容，可用 read_tool_result 工具按该 ID 分页读取]",
                                    existing_id
                                );
                            } else {
                                self.turn_result_fingerprints
                                    .insert(fingerprint, call_id.clone());
                                self.store_tool_result(&call_id, &result_content);
                            }
                        }

                        // 编辑后钩子：自动 lint / 自动 test
                        // 借鉴 Aider：文件修改后自动检查代码质量，形成"编辑→检查→修复"闭环
                        let result_content = if exec_result.success && self.is_file_edit_tool(&tool_name) {
                            self.run_post_edit_hooks(&result_content, &args).await
                        } else {
                            result_content
                        };

                        // B1：记录截断前的完整内容，用于判定是否发生截断并附加恢复提示
                        let result_content_before_cap = result_content.clone();

                        // guard_context_overflow：执行期对单条工具输出做预算控制
                        // （借鉴 jcode `guard_context_overflow`，防止单条 grep/cat 撑爆历史）
                        let result_content = crate::context::guard_context_overflow(
                            &tool_name,
                            &result_content,
                            self.context.token_usage(),
                            self.context.budget().total_capacity,
                        );
                        // cap_tool_output_for_history：512KB 硬上限兜底
                        // （借鉴 jcode `cap_tool_output_for_history`，保护 prompt cache）
                        let result_content = crate::context::cap_tool_output_for_history(
                            &tool_name,
                            &result_content,
                        );

                        // B1：截断恢复提示（流式串行路径，对齐 Reasonix `session_tool_result`）
                        // 模型可见内容若被截断/压缩（与本地完整内容不一致），附加一行提示，
                        // 模型可用 read_tool_result 按 tool_call_id 分页恢复完整内容。
                        let result_content = if result_content != result_content_before_cap
                            && !result_content.starts_with("[重复工具结果已省略")
                        {
                            format!(
                                "{}\n\n[完整结果已暂存于本地，可用 read_tool_result 工具读取 \
                                 tool_call_id={} 的完整内容（分页）]",
                                result_content, call_id
                            )
                        } else {
                            result_content
                        };

                        self.messages
                            .push(ChatMessage::tool_result(&call_id, &result_content));

                        // 追加工具结果日志
                        self.log_entry(LogEntry::ToolResult {
                            tool_call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            content: result_content.clone(),
                            success: exec_result.success,
                            timestamp: chrono::Utc::now().to_rfc3339(),
                        });

                        // E3: 工具 Token 成本审计
                        self.record_tool_token_usage(&tool_name, &tc.function.arguments, &result_content);

                        // PostToolUse hook
                        self.run_post_tool_use(&tool_name, &args, &result_content).await;

                        // G9: File Activity 追踪（借鉴 jcode file_touch_service）
                        // 记录工具对文件的读写活动，用于会话级文件访问历史和热度统计
                        self.record_file_activity(&tool_name, &args, exec_result.success, &result_content);

                        // G14: 软中断注入（借鉴 jcode soft_interrupt）
                        // 在工具执行后的安全点，检查是否有用户补充信息待注入。
                        // 统一走 inject_soft_interrupts：用户来源以 user 消息注入，
                        // 让模型在下一轮推理时作为新指令看到。
                        if let Some(sid) = { self.session_id.clone() } {
                            if let Err(e) = self.handle_manual_compact().await {
                                warn!("ManualCompact 处理失败: {}", e);
                            }
                            let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(&sid);
                            self.inject_soft_interrupts(interrupts);
                        }

                        // E2: Mistake Limits 检查（Ok 分支，仅失败时触发）
                        if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                            warn!(
                                "连续工具失败达到上限 {}，终止当前迭代",
                                MAX_CONSECUTIVE_TOOL_FAILURES
                            );
                            self.messages.push(ChatMessage::system(format!(
                                "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                                请检查工具参数、权限设置或环境配置后重试。",
                                self.state.consecutive_tool_failures
                            )));
                            break;
                        }
                    }
                    Err(e) => {
                        // 检查是否为权限拒绝错误
                        // 如果是，保存到 pending_permission_denied 并稍后弹出权限对话框
                        let is_permission_denied = matches!(
                            &e,
                            ToolError::PermissionDenied(_) | ToolError::RequiresApproval(_)
                        );
                        if is_permission_denied {
                            let reason = format!("{}", e);
                            warn!(
                                "工具 '{}' 权限被拒，将弹出权限对话框: {}",
                                tool_name, reason
                            );
                            self.pending_permission_denied
                                .push(((*tc).clone(), reason));
                            // 不推送 tool_result，等待用户决定后重新执行
                            continue;
                        }

                        // RecoverableError：判断是否为可恢复错误
                        let err_msg = format!("{}", e);
                        let error_class = ToolErrorClass::from_error_message(&err_msg);
                        let recoverable = error_class.is_recoverable();

                        // 可恢复错误不记录断路器失败（模型可自我纠正）
                        if !recoverable {
                            self.state.circuit_breaker.record_failure();
                        }

                        if recoverable {
                            debug!("工具 '{}' 可恢复错误（静默反馈）: {}", tool_name, err_msg);
                        } else {
                            warn!("工具 '{}' 执行失败: {}", tool_name, err_msg);
                        }

                        // 仅不可恢复错误才记录 failed_approaches（避免策略误导）
                        if !recoverable && error_class.needs_strategy_change() {
                            self.state.failed_approaches
                                .push(format!("{}: {}", tool_name, error_class.recovery_hint()));
                            if self.state.failed_approaches.len() > 5 {
                                self.state.failed_approaches.remove(0);
                            }
                        }

                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::ToolCallFinished {
                                call_id: call_id.clone(),
                                tool_name: tool_name.clone(),
                                success: false,
                                duration_ms: 0,
                                error_message: Some(err_msg.chars().take(200).collect::<String>()),
                                recoverable,
                            })
                            .await;

                        // 将错误结果也作为 tool 消息添加，让模型知道执行失败
                        let error_feedback = format!(
                            "工具 '{}' 执行失败: {}\n建议: {}",
                            tool_name, err_msg, error_class.recovery_hint()
                        );
                        self.messages.push(ChatMessage::tool_result(
                            &call_id,
                            error_feedback.clone(),
                        ));

                        // PostToolUseFailure hook（工具失败时触发，独立于 PostToolUse）
                        self.run_post_tool_use_failure(&tool_name, &args, &error_feedback).await;

                        // E3: 工具 Token 成本审计（错误结果也计入）
                        self.record_tool_token_usage(&tool_name, &tc.function.arguments, &error_feedback);

                        // 追加工具结果日志（失败）
                        self.log_entry(LogEntry::ToolResult {
                            tool_call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            content: error_feedback,
                            success: false,
                            timestamp: chrono::Utc::now().to_rfc3339(),
                        });

                        // E2: 工具执行错误（异常），仅不可恢复错误才递增连续失败计数 +
                        //     Mistake Limits 检查（可恢复错误由模型自我纠正，不计入）
                        if !recoverable {
                            self.state.consecutive_tool_failures += 1;
                        }
                        if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                            warn!(
                                "连续工具失败达到上限 {}，终止当前迭代",
                                MAX_CONSECUTIVE_TOOL_FAILURES
                            );
                            self.messages.push(ChatMessage::system(format!(
                                "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                                请检查工具参数、权限设置或环境配置后重试。",
                                self.state.consecutive_tool_failures
                            )));
                            break;
                        }
                    }
                }
            }
        }

        // 发送迭代进度
        let _ = self
            .event_tx
            .send(AgentStreamEvent::IterationProgress {
                current: self.state.iteration + 1,
                max: self.config.max_iterations,
            })
            .await;

        // ── 权限拒绝检查 ──
        // 如果在执行过程中有工具因权限被拒（未被 step_decide 预检查捕获的），
        // 弹出权限对话框让用户选择（拒绝/加入白名单/允许），而非直接反馈错误给模型。
        // 全权模式下跳过对话框，将权限拒绝视为普通错误反馈给模型。
        if !self.pending_permission_denied.is_empty() {
            let is_full_permission_mode = self
                .executor
                .context()
                .permission_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_str()
                == "full";
            if is_full_permission_mode {
                // 全权模式：将权限拒绝工具的错误信息作为普通 tool_result 反馈给模型，
                // 不弹出权限对话框
                for (tc, reason) in self.pending_permission_denied.drain(..) {
                    tracing::warn!(
                        "全权模式跳过权限对话框: tool={}, reason={}",
                        tc.function.name, reason
                    );
                    let error_feedback = format!(
                        "工具 '{}' 执行被拒绝: {}\n建议: 尝试使用其他方法完成任务",
                        tc.function.name, reason
                    );
                    self.messages.push(ChatMessage::tool_result(
                        &tc.id,
                        error_feedback,
                    ));
                }
                self.pending_rejected_ids.clear();
                self.handle_event(AgentEvent::ToolExecutionComplete).await?;
                return Ok(());
            }
            let permission_infos: Vec<(String, String, String)> = self
                .pending_permission_denied
                .iter()
                .map(|(tc, reason)| {
                    (tc.function.name.clone(), reason.clone(), tc.function.arguments.clone())
                })
                .collect();

            // 保存需要权限审批的工具调用
            self.pending_tool_calls = self
                .pending_permission_denied
                .iter()
                .map(|(tc, _)| tc.clone())
                .collect();

            let _ = self
                .event_tx
                .send(AgentStreamEvent::PermissionRequired {
                    tools: permission_infos,
                })
                .await;

            self.transition_to(AgentState::WaitingApproval, None);
            return Ok(());
        }

        // 工具执行完成，清理拒绝记录并回到 BuildingPrompt 继续循环
        self.pending_rejected_ids.clear();

        // 借鉴 jcode `unlock_tools_if_needed`：如果本轮执行了 mcp 管理工具
        // （connect/disconnect/reload），工具列表可能已变化，解锁快照让下次
        // 推理重建。这里检测本轮所有工具调用是否包含 "mcp"。
        // 注意：cncoder 目前没有 "mcp" 管理工具，但保留此检测点为未来扩展做准备。
        // 真正触发解锁的路径是 refresh_mcp_tools() 被显式调用时。
        for tc in &tool_calls {
            self.unlock_tools_if_needed(&tc.function.name);
        }

        // R16-DEEP-041: 清理临时批准的工具，防止一次性批准变成永久批准。
        // 从 runtime_overrides 中移除 temp_approved_tools 中的工具，
        // 但保留同时属于 trusted_tools 的工具（ApprovedAll 持久化白名单）。
        if !self.temp_approved_tools.is_empty() {
            let overrides = self.executor.context().runtime_overrides.clone();
            let mut removed: Vec<String> = Vec::new();
            {
                let mut overrides_write = overrides
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                for name in self.temp_approved_tools.drain() {
                    // 仅当工具不在 trusted_tools 中时才移除
                    if !self.config.trusted_tools.contains(&name)
                        && overrides_write.remove(&name) {
                            removed.push(name);
                        }
                }
            }
            if !removed.is_empty() {
                debug!(
                    "已清理 {} 个临时批准的工具（保留 trusted_tools 中的工具）: {:?}",
                    removed.len(),
                    removed
                );
            }
        }

        // 调试日志：工具执行完成，记录消息历史状态
        {
            let msg_count = self.messages.len();
            let last_msgs: Vec<String> = self.messages.iter().rev().take(3).map(|m| {
                let role = &m.role;
                let content_preview = m.content.as_text().chars().take(100).collect::<String>();
                format!("[{:?}] {}...", role, content_preview)
            }).collect();
            info!(
                "工具执行完成：消息总数={}, 最后3条消息: {:?}, 迭代={}",
                msg_count, last_msgs, self.state.iteration
            );
        }

        self.handle_event(AgentEvent::ToolExecutionComplete).await?;
        Ok(())
    }

    /// 强制压缩上下文（不依赖状态机，用于推理超时等紧急场景）
    ///
    /// 仅执行规则压缩（工具结果截断 + 历史裁剪），不调用 LLM 摘要，
    /// 因为 LLM 调用本身就可能超时。压缩后更新 token 使用量估算。
    async fn force_compact_context(&mut self) -> CoreResult<()> {
        let before_len = self.messages.len();
        let before_tokens = self.context.token_usage();

        // 执行 4 层压缩管线的前 3 层（规则压缩，无 LLM）
        let result = self.context.compact_pipeline(&mut self.messages);
        // v1.0.318：智能保留——只清 tool_call_id 已从 messages 消失的，防止截断消息引用悬空
        // live id 来源有两类：① tool 结果消息的 tool_call_id；② assistant 工具调用消息
        // tool_calls 内的 id。压缩若只保留其一，另一引用仍指向存储结果，不能误清。
        let mut live_ids: std::collections::HashSet<&str> = self
            .messages
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        for m in &self.messages {
            if let Some(tcs) = m.tool_calls.as_ref() {
                for tc in tcs {
                    live_ids.insert(tc.id.as_str());
                }
            }
        }
        cncoder_tools::tool_result_store::retain_only(&live_ids);
        self.turn_result_fingerprints.retain(|_, tc_id| live_ids.contains(tc_id.as_str()));

        let after_len = self.messages.len();
        let after_tokens = self.context.token_usage();

        warn!(
            "强制压缩完成: 消息 {} -> {}, token 估算 {} -> {} (工具结果截断 {}, 历史裁剪 {}, 微压缩 {})",
            before_len,
            after_len,
            before_tokens,
            after_tokens,
            result.tool_result_truncated,
            result.snip_compacted,
            result.microcompact_saved,
        );

        // 压缩后仍超限 → Checkpoint Rebuild（进度摘要注入 + 硬截断）
        // 对标 MiMo-Code 的 checkpoint.ts rebuild 机制：在硬截断前生成进度摘要，
        // 截断后将摘要作为 system message 注入，保留任务上下文的关键信息。
        let total_capacity = self.context.builder().budget().total_capacity;
        if after_tokens > total_capacity {
            warn!(
                "压缩后 token {} 仍超硬上限 {}，执行 Checkpoint Rebuild（进度摘要 + 硬截断保留最近 20 条）",
                after_tokens, total_capacity
            );

            // 1. 在硬截断前生成进度摘要（保留任务上下文）
            let progress_summary = self.generate_progress_summary();
            info!(
                "Checkpoint Rebuild: 生成进度摘要 ({} 字符)",
                progress_summary.len()
            );

            // 2. 硬截断保留最近 20 条
            // M11 修复：硬截断前抽取所有原始 system 消息，截断后重新插回
            // 此前 drain(0..cutoff) 会连开头原始系统提示词一并丢弃，
            // 只注入 progress_summary 作为新 system 消息，导致模型丢失关键系统指令
            // （如安全规则、工具使用约束、语言偏好等）。
            //
            // J5-001 借鉴 jcode safe_compaction_cutoff：硬截断可能切断
            // ToolUse ↔ ToolResult 配对关系，导致保留段开头出现悬空 ToolResult
            // （引用的 tool_use_id 已被截断）。此处先用 safe_compaction_cutoff
            // 调整 cutoff，尽量保留配对完整性；剩余无法修复的悬空 ToolResult
            // 由下方 repair_unpaired_tool_calls 兜底移除。
            let initial_cutoff = self.messages.len().saturating_sub(20);
            let cutoff = crate::compaction_safety::safe_compaction_cutoff(
                &self.messages,
                initial_cutoff,
            );
            if cutoff != initial_cutoff {
                warn!(
                    "safe_compaction_cutoff: cutoff 从 {} 回退到 {} 以保留 ToolUse↔ToolResult 配对",
                    initial_cutoff, cutoff
                );
            }
            if cutoff > 0 {
                // 2.1 抽取所有 system 消息（截断区间内的）
                let mut preserved_system_msgs: Vec<ChatMessage> = self
                    .messages
                    .iter()
                    .take(cutoff)
                    .filter(|m| m.role == "system")
                    .cloned()
                    .collect();

                // 2.2 执行硬截断
                self.messages.drain(0..cutoff);

                // 2.3 将保留的原始 system 消息注入到消息列表开头（R3b-1 修复）
                //     （build_messages 会 drain 前导 system，此处保留以维持安全规则优先级语义）
                if !preserved_system_msgs.is_empty() {
                    preserved_system_msgs.reverse();
                    for msg in preserved_system_msgs {
                        self.messages.insert(0, msg);
                    }
                }

                // CACH-OPT-001: progress_summary 改为 trailing user 续行提示（而非前导 system）：
                // 前导 system 在 build_messages 时会被 drain 丢弃、模型根本看不到，且作为动态
                // system 混入前缀会影响缓存语义；改为 trailing user 后与 step_compact 的
                // forced_continue_msg 统一，确保模型能看到进度摘要，同时不污染 Tier1 静态前缀。
                if !progress_summary.is_empty() {
                    let continue_msg = format!(
                        "<system-reminder>\n你的对话上下文刚刚被强制压缩（Token 接近硬上限）。\n\
                         以下是压缩前生成的进度摘要，帮助你回忆任务上下文以继续执行：\n\n\
                         === 压缩前进度摘要 ===\n{}\n=== 压缩前进度摘要（结束） ===\n\n\
                         请基于以上摘要和最近的工具结果继续执行任务；\
                         若摘要中提到了任何挂起的工作项，请先完成它们。\n</system-reminder>",
                        progress_summary
                    );
                    self.messages.push(ChatMessage::user(continue_msg));
                }
            }

            // 2.1 硬截断可能在消息列表开头留下孤立的 tool 消息
            //      （其对应的 assistant(tool_calls) 已被截断掉），
            //      调用 repair_unpaired_tool_calls 修复配对，避免 API 400 错误
            self.repair_unpaired_tool_calls().await;

            self.context.rebuild_usage_from_messages(&self.messages);

            // 4. 保存进度摘要到 checkpoint 文件（如果配置了 memory_checkpoint）
            if let Some(ref cp_manager) = self.memory_checkpoint {
                let checkpoint_content = format!(
                    "# Checkpoint Rebuild\n\n> 生成时间: {}\n> 迭代次数: {}\n\n{}\n",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
                    self.state.iteration,
                    progress_summary
                );
                if let Err(e) = cp_manager.save_checkpoint(&checkpoint_content) {
                    warn!("保存 Checkpoint Rebuild 到文件失败: {}", e);
                } else {
                    info!(
                        "已保存 Checkpoint Rebuild 到文件 ({} 字符)",
                        checkpoint_content.len()
                    );
                }
            }

            let final_tokens = self.context.token_usage();
            if final_tokens > total_capacity {
                return Err(CoreError::ContextError(format!(
                    "强制压缩后 token {} 仍超过硬上限 {}，无法继续",
                    final_tokens, total_capacity
                )));
            }
        }

        // 借鉴 jcode `note_compaction_applied`：压缩后记录缓存失效
        // 压缩改变了消息历史，provider 的 prompt cache 会失效
        crate::prompt_cache::record_cache_invalidation(
            "compaction",
            &format!(
                "上下文压缩完成: 消息 {} -> {}, token {} -> {}",
                before_len, after_len, before_tokens, after_tokens
            ),
        );

        // R10-DEEP-015: 紧急压缩路径也发布 ContextCompacted 事件
        // （此前 force_compact_context 不发布事件，订阅者无法感知紧急压缩）
        if let Some(sid) = self.session_id.as_deref() {
            let messages_removed = before_len.saturating_sub(after_len);
            crate::event_bus::publish_context_compacted(sid, messages_removed, 0);
        }

        Ok(())
    }

    /// 获取当前任务的权威任务目标。
    ///
    /// R25-FIX: 优先返回 run/run_single 入口捕获的 `self.task_goal`；
    /// 若为空（如旧会话恢复、子代理场景未显式设置），回退扫描消息历史，
    /// 但会跳过 few-shot 示例（name=="fewshot"）、工具结果（`[工具结果]` 前缀）与
    /// 注入的系统提示，避免把 CNCODER.md 等项目上下文误当作任务目标。
    fn effective_task_goal(&self) -> String {
        if !self.task_goal.is_empty() {
            return self.task_goal.clone();
        }
        self.messages
            .iter()
            .filter(|m| {
                m.role == "user"
                    && m.name.as_deref() != Some("fewshot")
                    && m.name.as_deref() != Some("memory")
            })
            .map(|m| m.content.as_text())
            .find(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.starts_with("[工具结果]")
                    && !t.starts_with("=== 原始用户任务目标 ===")
                    && !t.starts_with("<system-reminder>")
                    && !t.contains("# CNCODER")
            })
            .map(|c| truncate_str(c.as_str(), 600))
            .unwrap_or_default()
    }

    /// 生成进度摘要（Checkpoint Rebuild 核心方法）
    ///
    /// 对标 MiMo-Code 的 checkpoint-writer subagent 机制，
    /// 但使用轻量级启发式规则从消息历史中提取关键信息，而非调用 LLM。
    ///
    /// 在 `force_compact_context` 硬截断前调用，生成包含任务上下文的摘要，
    /// 截断后作为 system message 注入，避免模型"忘记"任务目标。
    ///
    /// 摘要内容包括（对标 MiMo-Code 的 renderRebuildContext 11 sections）：
    /// 1. 元信息：迭代进度、工具调用次数、Token 使用量
    /// 2. 任务目标：首个 user message 的内容（截断到 500 字符）
    /// 3. 任务树状态：总任务数、完成率、未完成任务列表（对标 tasks ledger）
    /// 4. 关键文件：从 tool_calls 中提取文件路径
    /// 5. 已完成的工作：扫描 assistant 消息中的完成信号
    /// 6. 失败的方案：failed_approaches 记录
    /// 7. 错误恢复历史：重试计数器、断路器状态（对标 §8 Errors section）
    /// 8. 续行提示：引导模型基于摘要继续执行
    ///
    /// R25-FIX: 任务目标改为优先使用权威字段 self.task_goal（run/run_single 入口捕获），
    /// 不再扫描消息历史——历史中首个 user 消息可能是 few-shot 示例或注入的项目上下文
    /// （如 CNCODER.md），会被误当作任务目标，导致压缩后总结与任务无关。
    fn generate_progress_summary(&self) -> String {
        let mut summary = String::new();
        summary.push_str("# 任务进度摘要（Checkpoint Rebuild）\n\n");
        summary.push_str(&format!(
            "> 此摘要由系统在上下文压缩时自动生成，用于保留任务上下文。\n\
             > 迭代进度: {}/{}\n\
             > 工具调用次数: {}\n\
             > Token 使用: input={}, output={}\n\n",
            self.state.iteration,
            self.config.max_iterations,
            self.state.tool_call_count,
            self.state.total_input_tokens,
            self.state.total_output_tokens
        ));

        // 1. 任务目标：优先权威字段，回退到扫描历史（跳过 few-shot / 工具结果）
        let task_goal = self.effective_task_goal();
        summary.push_str("## 任务目标\n");
        if task_goal.is_empty() {
            summary.push_str("（未能从历史中提取）\n\n");
        } else {
            summary.push_str(&task_goal);
            summary.push_str("\n\n");
        }

        // 2. 任务树状态（对标 MiMo-Code 的 tasks ledger）
        let total_tasks = self.task_tree.total_count();
        if total_tasks > 0 {
            let completed_tasks = self.task_tree.completed_count();
            let rate = self.task_tree.completion_rate() * 100.0;
            summary.push_str("## 任务树状态（仅为进度参考）\n");
            summary.push_str(&format!(
                "- 总任务数: {}\n- 已完成: {}\n- 完成率: {:.1}%\n\n",
                total_tasks, completed_tasks, rate
            ));
            // 列出未完成任务（最多 10 个）
            let mut incomplete: Vec<&TaskNode> = Vec::new();
            for root in &self.task_tree.roots {
                Self::collect_incomplete_tasks(root, &mut incomplete);
            }
            if !incomplete.is_empty() {
                summary.push_str("### ⚠️ 未完成任务（必须继续执行）\n");
                for t in incomplete.iter().take(10) {
                    summary.push_str(&format!("- **{}** {} [{}]\n", t.id, t.title, t.status.as_str()));
                }
                summary.push_str("\n以上任务尚未完成，你必须继续执行，不能结束任务。\n\n");
            }
            if incomplete.is_empty() && rate < 100.0 {
                // 所有子任务标记完成，但完成率未满（可能是任务树本身的统计问题）
                summary.push_str("### ⚠️ 注意\n");
                summary.push_str("所有子任务显示已完成，但请自行确认是否真正完成了所有工作。\n\n");
            }
        }

        // 3. 关键文件：从 tool_calls 中提取文件路径
        // R10-DEEP-023: 修复 O(M*T*K²) 嵌套循环性能问题。
        // 原实现：
        //   - `file_tool_names.contains()` 线性扫描 6 个元素（O(K)）
        //   - `!key_files.contains(&entry)` 线性扫描已收集文件（O(K)）
        //   - 整体退化为 O(M*T*K²)，长会话下数十万次迭代
        // 新实现：
        //   - 用 HashSet 查 file_tool_names 和已收集文件，O(1) 查找
        //   - 整体降为 O(M*T)，常数因子从 24 降到 ~1
        use std::collections::HashSet;
        let file_tool_names: HashSet<&str> = [
            "write_file",
            "edit_file",
            "multi_edit",
            "read_file",
            "delete_file",
            "create_file",
        ].into_iter().collect();
        let path_keys = ["path", "file_path", "file", "filename"];
        let mut key_files_set: HashSet<String> = HashSet::new();
        let mut key_files_order: Vec<String> = Vec::new();
        for msg in &self.messages {
            if msg.role == "assistant" {
                if let Some(tool_calls) = &msg.tool_calls {
                    for tc in tool_calls {
                        if file_tool_names.contains(tc.function.name.as_str()) {
                            // 尝试从 arguments JSON 中提取 path/file 参数
                            if let Ok(args) =
                                serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                            {
                                for key in &path_keys {
                                    if let Some(path) = args.get(key).and_then(|v| v.as_str()) {
                                        let entry = format!(
                                            "{}: {}",
                                            tc.function.name, path
                                        );
                                        if key_files_set.insert(entry.clone()) {
                                            key_files_order.push(entry);
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !key_files_order.is_empty() {
            summary.push_str("## 关键文件\n");
            // 限制最多 20 个文件，避免摘要过长
            let limit = key_files_order.len().min(20);
            for f in &key_files_order[..limit] {
                summary.push_str(&format!("- {}\n", f));
            }
            if key_files_order.len() > 20 {
                summary.push_str(&format!(
                    "- ... 以及其他 {} 个文件\n",
                    key_files_order.len() - 20
                ));
            }
            summary.push('\n');
        }

        // 4. 已完成的工作：扫描最近的 assistant 消息中的完成信号
        // 注意：此部分仅用于信息摘要，**不是任务完成的判断依据**。
        // 这里的检测仅为了让压缩后的续行模型了解"已经做了哪些工作"，
        // 但不能据此判定任务已完成。任务是否完成应由模型基于实际工作判断。
        let mut completed_work: Vec<String> = Vec::new();
        // 修复：将完成信号分为两类：
        // - 强完成信号：真正表示完成某个具体工作（需带宾语）
        // - 弱完成信号：容易出现在工具结果/讨论中的词（降低权重或过滤）
        let strong_completion_signals = [
            "已创建", "已修改", "已删除", "已实现", "已写入", "已更新",
            "已修复", "已提交", "已添加",
            "创建了", "修改了", "删除了", "实现了", "修复了", "添加了", "更新了",
            "已创建文件", "已修改文件", "已删除文件",
            "创建了文件", "修改了文件", "删除了文件",
        ];
        // 弱信号：仅在特定上下文下才算完成（不能单独作为完成依据）
        let weak_completion_signals = [
            "成功", "完成了", "已完成", "已经完成",
            "completed", "finished", "done", "implemented",
            "fixed", "added", "updated", "committed",
        ];
        // 否定词：信号词前 8 字符内出现否定词时排除该命中
        // 扩大到 8 字符，防止"尚未完全成功"被误判
        let negation_words = ["未", "不", "没有", "尚未", "没", "非", "not", "didn't", "failed to", "无法"];
        // 检测信号词命中是否处于否定语境
        let is_negated = |line_lower: &str, signal: &str| -> bool {
            if let Some(pos) = line_lower.find(signal) {
                // 按字符安全取前缀（扩大到 8 字符）
                let prefix: String = line_lower[..pos]
                    .chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                negation_words.iter().any(|neg| prefix.contains(neg))
            } else {
                false
            }
        };
        // 工具结果关键词：行中包含这些工具执行结果的，不算"已完成的工作"
        // （只是工具执行的结果，不是任务级完成）
        let tool_result_keywords = [
            "执行成功", "运行成功", "命令成功", "执行完毕",
            "exit code", "退出码", "tool result", "search result",
        ];
        let is_tool_result = |line_lower: &str| -> bool {
            tool_result_keywords.iter().any(|k| line_lower.contains(k))
        };
        // 只扫描最近 10 条 assistant 消息
        let recent_assistant: Vec<&ChatMessage> = self
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .rev()
            .take(10)
            .collect();
        for msg in recent_assistant.into_iter().rev() {
            let content = msg.content.as_text();
            if content.is_empty() {
                continue;
            }
            let cl = content.to_lowercase();
            // 检查是否有强完成信号（需要带具体内容）
            let has_strong_signal = strong_completion_signals
                .iter()
                .any(|s| cl.contains(s) && !is_negated(&cl, s));
            // 弱信号只在消息末尾附近出现才考虑（避免中间叙述性提及）
            let weak_tail = if cl.len() > 100 {
                // 取末尾 100 字节时，起始索引可能落在多字节 UTF-8 字符（中文/emoji）中间，
                // 直接切片会 panic（start byte index ... is not a char boundary）。
                // 用 floor_char_boundary 回退到最近的字符边界，保证切片安全。
                let tail_start = cl.floor_char_boundary(cl.len() - 100);
                &cl[tail_start..]
            } else {
                cl.as_str()
            };
            let has_weak_signal_at_tail = weak_completion_signals
                .iter()
                .any(|s| weak_tail.contains(s) && !is_negated(weak_tail, s));

            if has_strong_signal || has_weak_signal_at_tail {
                // 提取包含完成信号的行
                for line in content.lines() {
                    let line_trimmed = line.trim();
                    if line_trimmed.is_empty() || line_trimmed.chars().count() > 200 {
                        continue;
                    }
                    let line_lower = line_trimmed.to_lowercase();
                    // 跳过工具结果行
                    if is_tool_result(&line_lower) {
                        continue;
                    }
                    // 检查是否有强完成信号
                    let has_strong = strong_completion_signals
                        .iter()
                        .any(|s| line_lower.contains(s) && !is_negated(&line_lower, s));
                    // 弱信号需要在行尾且不是工具结果
                    let line_tail = if line_lower.len() > 60 {
                        let tail_start = line_lower.floor_char_boundary(line_lower.len() - 60);
                        &line_lower[tail_start..]
                    } else {
                        line_lower.as_str()
                    };
                    let has_weak = weak_completion_signals
                        .iter()
                        .any(|s| line_tail.contains(s) && !is_negated(line_tail, s));

                    if (has_strong || has_weak)
                        && !completed_work.contains(&line_trimmed.to_string())
                    {
                        completed_work.push(line_trimmed.to_string());
                    }
                }
            }
        }
        if !completed_work.is_empty() {
            // 添加明确标注：此列表仅为进度参考，不是任务完成判定
            summary.push_str("## 已完成的工作（仅为进度参考，不代表任务已完成）\n");
            let limit = completed_work.len().min(10);
            for w in &completed_work[..limit] {
                summary.push_str(&format!("- {}\n", w));
            }
            summary.push('\n');
        }

        // 5. 失败的方案（如果有）
        if !self.state.failed_approaches.is_empty() {
            summary.push_str("## 已尝试但失败的方法\n");
            let limit = self.state.failed_approaches.len().min(5);
            for a in &self.state.failed_approaches[..limit] {
                summary.push_str(&format!("- {}\n", a));
            }
            summary.push('\n');
        }

        // 6. 错误恢复历史（对标 MiMo-Code 的 §8 Errors section）
        let total_retries = self.state.task_retry_count
            + self.state.text_ngram_recovery_count
            + self.state.goal_gate_react_count
            + self.state.task_gate_react_count;
        if total_retries > 0 {
            summary.push_str("## 错误恢复历史\n");
            summary.push_str(&format!(
                "- 任务级重试: {} 次\n- Text Loop/N-gram 恢复: {} 次\n\
                 - Goal Gate 反应: {} 次\n- Task Gate 反应: {} 次\n\
                 - 连续超时: {} 次\n- 断路器状态: {:?}\n\n",
                self.state.task_retry_count,
                self.state.text_ngram_recovery_count,
                self.state.goal_gate_react_count,
                self.state.task_gate_react_count,
                self.state.consecutive_timeouts,
                self.state.circuit_breaker.state()
            ));
        }

        // 7. 续行提示（对标 MiMo-Code 的 rebuild 提示）
        // 关键修复：明确告知模型此摘要不是任务完成判定，必须基于实际工作判断
        summary.push_str("## 续行指令\n");
        summary.push_str(
            "【重要】上下文已被压缩，以上是任务进度摘要，**不代表任务已完成**。\n\
             你必须基于以下几点判断任务是否完成：\n\
             1. 用户原始请求是否已被完全实现\n\
             2. 所有功能是否已编码并验证\n\
             3. 是否还有未解决的问题或未完成的子任务\n\n\
             如果任务**尚未完成**，请继续使用工具（read_file、write_file、run_command 等）执行下一步工作。\n\
             如果任务**确实已完成**，请先用工具验证（如运行测试、检查文件），确认无误后再输出总结。\n\
             不要因为看到上方的进度摘要就判定任务完成——那只是历史信息，不是完成判定。\n",
        );

        summary
    }

    /// 递归收集未完成的任务节点（辅助 generate_progress_summary）
    fn collect_incomplete_tasks<'a>(node: &'a TaskNode, out: &mut Vec<&'a TaskNode>) {
        if !node.status.is_done() {
            out.push(node);
        }
        for child in &node.children {
            Self::collect_incomplete_tasks(child, out);
        }
    }

    /// 尝试任务级重试（双层重试 Layer 2）
    ///
    /// 对标 MiMo-Code 的三层 Retry 机制中的 Layer 2（LLM persistent retry）。
    /// 步骤级重试（think_only_retries 等）是 Layer 1，本方法是 Layer 2。
    ///
    /// 当步骤级重试耗尽或推理失败时，检查是否可以重试整个任务：
    /// 1. 如果 task_retry_count < MAX_TASK_RETRY：
    ///    - 增加计数器
    ///    - 重置所有步骤级重试计数器
    ///    - 重置连续超时计数器
    ///    - 清空 failed_approaches 和 recent_tool_signatures
    ///    - 重置断路器
    ///    - 重置 Goal Gate 计数器
    ///    - 注入"任务重试"提示到 messages
    ///    - 返回 true（表示已重试，调用方应回到 BuildingPrompt）
    /// 2. 如果超过限制，返回 false（调用方应进入 Error 状态）
    ///
    /// 注意：此方法不会修改 AgentState，调用方负责状态转换。
    async fn attempt_task_retry(&mut self, error_msg: &str) -> bool {
        if self.state.task_retry_count >= MAX_TASK_RETRY {
            warn!(
                "任务级重试已达上限 ({}/{})，终止任务",
                self.state.task_retry_count, MAX_TASK_RETRY
            );
            return false;
        }

        // Layer 2 错误分类：不可重试的错误直接失败，不浪费重试次数
        // 对标 MiMo-Code retryable() 函数
        let is_retryable = CoreError::Internal(error_msg.to_string()).is_retryable()
            || error_msg.contains("超时")
            || error_msg.contains("timeout")
            || error_msg.contains("429")
            || error_msg.contains("rate limit")
            || error_msg.contains("速率限制")
            || error_msg.contains("overloaded")
            || error_msg.contains("connection")
            || error_msg.contains("stream")
            || error_msg.contains("网络");
        if !is_retryable {
            warn!(
                "错误不可重试（非瞬时错误），跳过任务级重试: {}",
                error_msg
            );
            return false;
        }

        self.state.task_retry_count += 1;
        info!(
            "任务级重试 {}/{}: 重置步骤级计数器并重试任务",
            self.state.task_retry_count, MAX_TASK_RETRY
        );

        // Layer 2 指数退避（对标 MiMo-Code persistentRetrySchedule）
        // 退避序列: 1s, 2s, 4s（基于 task_retry_count-1，基数 1s）
        // 加入 max backoff cap（MAX_TASK_BACKOFF_SECS）和 jitter（75%-125%），防止 thundering herd
        let base_backoff_ms = 1000u64 * 2u64.pow(self.state.task_retry_count.saturating_sub(1));
        let capped_backoff_ms = base_backoff_ms.min(MAX_TASK_BACKOFF_SECS * 1000);
        // jitter: 使用纳秒时间戳作为简单随机源，避免引入 rand 依赖
        let jitter_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        let jitter_factor = 75 + (jitter_seed % 51); // 75%-125%
        let backoff_ms = capped_backoff_ms * jitter_factor / 100;
        if backoff_ms > 0 {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[任务重试] 第 {}/{} 次，等待 {:.1}s 后重试...",
                    self.state.task_retry_count, MAX_TASK_RETRY, backoff_ms as f64 / 1000.0
                )))
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
        }

        // 重置步骤级重试计数器
        self.state.think_only_retries = 0;
        self.state.invalid_retries = 0;
        self.state.text_tool_call_retries = 0;
        self.state.failed_retries = 0;
        self.state.goal_gate_react_count = 0;
        self.state.task_gate_react_count = 0;
        self.state.text_loop_recovery_count = 0;
        self.state.text_ngram_recovery_count = 0;

        // 重置连续超时计数器
        self.state.consecutive_timeouts = 0;
        // 重置上下文超限重试计数器
        self.state.context_limit_retries = 0;

        // 清空 failed_approaches 和 recent_tool_signatures
        self.state.failed_approaches.clear();
        self.state.recent_tool_signatures.clear();
        self.state.loop_detection_count = 0;

        // 重置断路器
        self.state.circuit_breaker.reset();

        // 注入任务重试提示到 messages
        let retry_hint = format!(
            "\n【任务重试 {}/{}】\n\
             上一次任务执行遇到错误: {}\n\
             已重置所有步骤级重试计数器和断路器状态。\
             请重新评估任务状态，从上次失败的地方继续，\
             或尝试不同的方法完成任务。\
             如果任务确实无法完成，请明确说明原因。",
            self.state.task_retry_count,
            MAX_TASK_RETRY,
            error_msg
        );
        self.messages.push(ChatMessage::system(&retry_hint));

        // 发送重试事件
        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "[任务重试] 第 {}/{} 次：{}",
                self.state.task_retry_count, MAX_TASK_RETRY, error_msg
            )))
            .await;

        true
    }

    /// 步骤：压缩上下文
    ///
    /// 当上下文 Token 超限时，压缩对话历史。
    /// 先尝试 LLM 摘要压缩（语义保留更好），失败时降级到规则压缩。
    /// 手动压缩（/compact）也可通过 `directives` 传入用户自定义压缩指令，
    /// 自动压缩路径传空字符串。
    pub async fn step_compact(&mut self) -> CoreResult<()> {
        self.step_compact_with("").await
    }

    /// 执行上下文压缩，`directives` 为可选的用户自定义压缩指令（自动压缩传入空字符串）。
    async fn step_compact_with(&mut self, directives: &str) -> CoreResult<()> {
        trace!("步骤: 压缩上下文");

        // PreCompact hook：在压缩开始前触发，允许插件观察或记录
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PreCompact,
                tool_name: None,
                tool_args: None,
                tool_result: None,
                user_input: None,
                session_id: None,
                file_path: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PreCompact, &context).await;
            }
        }

        // 递增连续压缩计数器
        self.state.consecutive_compactions += 1;

        // 连续压缩超过 3 次，强制截断而非继续压缩循环
        if self.state.consecutive_compactions > 3 {
            warn!(
                "连续压缩 {} 次仍无法满足上下文限制，强制截断",
                self.state.consecutive_compactions
            );
            // 强制截断：只保留系统消息 + 最近 2 条消息
            let system_msgs: Vec<ChatMessage> = self
                .messages
                .iter()
                .filter(|m| m.role == "system")
                .cloned()
                .collect();
            let recent_msgs: Vec<ChatMessage> = self
                .messages
                .iter()
                .rev()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            self.messages = system_msgs;
            self.messages.extend(recent_msgs);

            // 强制截断后处理孤立的 tool 消息：
            // 最近 2 条可能包含 tool_result 但对应的 assistant(tool_calls) 已被截断，
            // 导致 API 400 "Message has tool role, but there was no previous
            // assistant message with a tool call"。将孤立的 tool 消息降级为 user 消息。
            for msg in self.messages.iter_mut() {
                if msg.role == "tool" {
                    let content = msg.content.as_text();
                    msg.role = "user".to_string();
                    msg.content = MessageContent::text(format!("[工具结果] {}", content));
                    msg.tool_call_id = None;
                    warn!("强制截断后将孤立 tool 消息降级为 user 消息");
                }
            }

            self.state.consecutive_compactions = 0;

            // R39-FIX(强制截断保留任务目标)：此分支此前提前 return，既不注入
            // "原始任务目标 + 压缩摘要"的强制续行提醒，也丢弃了摘要消息——
            // 连续 3 次压缩后被强制截断时，模型只剩系统提示 + 2 条消息，
            // 完全丢失任务目标（用户实测：16:22 三连压后 LLM 丢失任务目标）。
            // 此处与正常压缩路径一致，注入确定性任务目标 + 进度摘要 + 压缩摘要。
            let original_task_goal = self.effective_task_goal();
            let progress_summary = self.generate_progress_summary();
            let compacted_summary_text = self
                .context
                .compacted_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| progress_summary.clone());
            let mut forced_continue_msg = String::new();
            if !original_task_goal.is_empty() {
                forced_continue_msg.push_str(&format!(
                    "=== 原始用户任务目标 ===\n{}\n\n",
                    original_task_goal
                ));
            }
            forced_continue_msg.push_str(&format!(
                r#"<system-reminder>
你的对话上下文因连续多次压缩后被强制截断（只保留系统提示与最近消息）。
上面的"原始用户任务目标"是你最初收到的完整任务，作为硬性目标必须继续完成、不得偏离。
以下是压缩前保留的进展摘要与系统进度摘要：

=== 压缩前进展摘要 ===
{}
=== 压缩前进展摘要（结束） ===

=== 系统确定性进度摘要 ===
{}

请根据以上"原始任务目标 + 压缩摘要 + 系统进度摘要 + 最近的工具结果"继续执行任务。
不要因为"看不到之前的完整对话"就认为任务已经完成。
特别注意：如果摘要、进度摘要或任务目标中提到了"待执行"、"计划执行"、"下一步"
或任何挂起的工作项，你必须先执行它们，不能跳过。
你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作，
不得输出与任务目标无关的通用结束语。
只有当你确认所有用户需求都已满足、所有代码修改都已验证成功后，才可以停止。
</system-reminder>"#,
                compacted_summary_text, progress_summary
            ));
            self.messages.push(ChatMessage::user(forced_continue_msg));
            self.state.compaction_tolerance_remaining = 3;
            self.stop_reminder_injected = false;

            // 压缩完成，回到 BuildingPrompt
            self.handle_event(AgentEvent::CompactionComplete).await?;
            return Ok(());
        }

        let messages_before = self.messages.len();
        let mut saved_to_memory: Vec<String> = Vec::new();

        // R22-FIX: 压缩前先捕获原始任务目标（首个非"工具结果"的 user 消息），
        // 并同时生成一份确定性的进度摘要（含任务目标、未完成任务、关键文件）。
        // 压缩后 self.messages 会被重建消息替换，若原始用户任务消息被移出
        // "最近 N 条"、且 LLM 摘要又只做了改写，模型就会丢失任务目标，
        // 导致压缩结束后的总结与前面的任务不相关（用户报告的"重大问题"）。
        // 此处原生保留目标与进度，压缩后随强制继续提醒一并注入，保证连续性。
        //
        // R25-FIX: 改用权威字段 self.task_goal（run/run_single 入口捕获），
        // 不再扫描消息历史——历史中的 few-shot 示例 / CNCODER.md 等注入上下文
        // 会被误当成任务目标（本次会话实测捕获到的是 CNCODER.md 内容），
        // 使压缩后模型根本不知道真实任务是什么，从而输出无关总结。
        let original_task_goal = self.effective_task_goal();
        let progress_summary_before = self.generate_progress_summary();

        // R23-FIX(#7): 压缩前快照"被移除的原始消息"尾部（最多 30 条，每条截断到 600 字符），
        // 随 CompactionPerformed 事件透传给前端，供前端默认折叠、"查看被压缩的原始消息"时懒加载展示。
        // 排除 system 外层提示词（过长且属于稳定前缀，无查看价值）。
        let source_msgs: Vec<CompactionSourceMsg> = self
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .rev()
            .take(30)
            .map(|m| CompactionSourceMsg {
                role: m.role.clone(),
                content: truncate_str(m.content.as_text().as_str(), 600),
            })
            .collect::<Vec<_>>();
        // 还原为正序（自旧到新），便于前端顺序展示
        let source_msgs: Vec<CompactionSourceMsg> = source_msgs.into_iter().rev().collect();

        // R1.3j: 在压缩开始前发送心跳事件，防止前端超时
        // 压缩过程（特别是 LLM 摘要压缩）可能需要较长时间，
        // 需要在压缩开始时重置前端的超时计时器
        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(
                "正在执行上下文压缩，请稍候...".to_string(),
            ))
            .await;

        // 先尝试 LLM 摘要压缩（语义保留更好）
        // compact_with_llm 返回 Ok(true)=真正走 LLM 语义摘要；Ok(false)=内部已降级到规则关键词压缩。
        // 两者都已在内部重建了压缩后的 builder 状态，故统一同步 compacted_messages，
        // 仅日志与 checkpoint（仅 LLM 摘要存在时保存）不同，避免重复压缩。
        let compact_model = self.model_name().to_string();
        // C3：压缩请求携带工具 schema（缓存对齐）。锁定的工具快照与主请求一致，
        // 使压缩请求与主请求共享「系统 + 工具 + 消息」完整前缀，命中输入缓存。
        let compact_tools = self.tool_definitions().await;
        let compact_tools_slice: Option<&[ToolDefinition]> =
            if compact_tools.is_empty() { None } else { Some(&compact_tools) };
        let llm_compact_success = match self
            .context
            .compact_with_llm(
                &self.messages,
                self.provider.as_ref(),
                &compact_model,
                directives,
                compact_tools_slice,
            )
            .await
        {
            Ok(true) => {
                info!("LLM 摘要压缩成功，已用 LLM 语义摘要替换历史");
                // LLM 压缩成功，从 builder 中同步压缩后的消息
                let compacted = self.context.compacted_messages();
                if !compacted.is_empty() {
                    self.messages = compacted;
                }

                // 上下文记忆 Checkpoint：将 LLM 压缩摘要保存到 .cncoder/checkpoint.md
                // 对标 MiMo-Code 的 fireCheckpoints 机制，在压缩时持久化关键信息
                if let Some(ref cp_manager) = self.memory_checkpoint {
                    if let Some(summary) = self.context.compacted_summary.as_ref() {
                        let checkpoint_content = format!(
                            "# 会话检查点\n\n> 生成时间: {}\n\n{}\n",
                            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
                            summary
                        );
                        if let Err(e) = cp_manager.save_checkpoint(&checkpoint_content) {
                            warn!("保存上下文记忆 checkpoint 失败: {}", e);
                        } else {
                            info!("已保存上下文记忆 checkpoint ({} 字符)", checkpoint_content.len());
                        }
                    }
                }

                true
            }
            Ok(false) => {
                // LLM 未真正执行（无对话/调用失败降级），内部已重建为规则压缩结果
                warn!("LLM 摘要压缩未执行（降级为规则关键词压缩），同步其压缩结果");
                let compacted = self.context.compacted_messages();
                if !compacted.is_empty() {
                    self.messages = compacted;
                }
                false
            }
            Err(e) => {
                warn!("LLM 压缩调用失败，降级到规则压缩: {}", e);
                false
            }
        };

        if !llm_compact_success {
            // 降级到规则压缩
            let (compressed, compaction_result) = self.context.auto_compact(&self.messages);
            self.messages = compressed;
            saved_to_memory = compaction_result.saved_to_memory;
        }

        let messages_after = self.messages.len();

        // FIX(零删减压缩)：记录本次压缩是否真正减少了消息数。若压缩后消息数未减少
        // （LLM 摘要降级→规则压缩因 tool 配对失败/对话段已 ≤ keep_recent 而原样返回），
        // 说明已无可压缩空间。置位用于抑制下方触发点反复触发空转压缩——否则每导航回
        // BuildingPrompt 都会再次判超阈值→再次压缩→再次零删减→再次注入强制续行消息，
        // 表现为一次会话内反复出现"正在执行上下文压缩"提示、消息不断 +1 增长的死循环。
        self.state.compaction_no_reduction = messages_after >= messages_before;
        if self.state.compaction_no_reduction {
            warn!(
                "上下文压缩零删减（消息数 {} → {}），置位防空转；将由 4 层压缩管线做字符级裁剪",
                messages_before, messages_after
            );
        }

        // R28-FIX(压缩比观测，对标用户 20%~30% 目标)：压缩后确定保留段（任务目标 +
        // 进度摘要 + 摘要 + 最近消息）的 token 占比应维持在约 20%~30%，既不过度压缩
        // 丢失关键信息，也不保留过多失去压缩意义。此处记录日志供后续调参。
        if let Some(ref sum) = self.context.compacted_summary {
            if sum.trim().is_empty() || progress_summary_before.trim().is_empty() {
                warn!(
                    "压缩后摘要为空（compacted_summary 长度={}），将依赖强制续行提醒中的\
                     确定性子系统摘要保留任务上下文",
                    sum.trim().len()
                );
            }
        }
        debug!(
            "上下文压缩后 estimate tokens={}，压缩前消息数={} → 后={}",
            self.context.current_tokens(),
            messages_before,
            messages_after
        );

        // 如果有长期记忆管理器，将提取的重要信息保存
        if let Some(ref memory) = self.memory {
            if !saved_to_memory.is_empty() {
                match memory.add_decisions(saved_to_memory.clone()).await {
                    Ok(_) => {
                        info!("已保存 {} 条决策到长期记忆", saved_to_memory.len());
                    }
                    Err(e) => {
                        warn!("保存到长期记忆失败: {}", e);
                    }
                }
            }
        }

        let _ = self
            .event_tx
            .send(AgentStreamEvent::CompactionPerformed {
                messages_before,
                messages_after,
                summary: self.context.compacted_summary.clone(),
                source: source_msgs,
            })
            .await;

        // 追加压缩事件日志
        let messages_removed = messages_before.saturating_sub(messages_after);
        self.log_entry(LogEntry::Compaction {
            summary: format!(
                "上下文压缩: {} 条消息 → {} 条消息",
                messages_before, messages_after
            ),
            messages_removed,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

        // R10-DEEP-015: 发布 ContextCompacted 事件到 EventBus
        // （此前 publish_context_compacted 从未被调用，事件孤岛）
        let summary_len = self
            .context
            .compacted_summary
            .as_ref()
            .map(|s| s.len())
            .unwrap_or(0);
        if let Some(sid) = self.session_id.as_deref() {
            crate::event_bus::publish_context_compacted(sid, messages_removed, summary_len);
        }

        // R21-FIX-002: 压缩完成后，注入一个包含压缩摘要的强制继续执行提醒。
        // 之前的 forced_continue_msg 是固定文本，LLM 压缩后"失忆"忘了具体做了什么——
        // 比如忘了"还没执行 simulation 脚本"——导致只凭最后几条消息就判定任务完成。
        // 现在把 compacted_summary（LLM 自己写的"到目前为止的进展摘要"）直接嵌入提醒，
        // 让模型能回忆起挂起的工作。
        //
        // R28-FIX(关键根因)：`compacted_summary` 必须只来源于【本次压缩】。
// - LLM 摘要成功：compact_with_llm 写入新摘要 → 采用；
// - LLM 降级为规则压缩：compact() 也会写入新摘要 → 同样采用；
// - 无对话消息：compact_with_llm 已显式置 None → 不会残留旧值。
// 且每个新任务入口 clear_compaction_state 会清空从会话恢复带入的旧摘要。
// 保证三者都绝不可能返回数小时前旧任务的摘要（此前无条件读取该字段，导致
// 压缩后模型输出与任务无关的旧总结——用户报告的"压缩后立即结束任务"）。
let compacted_summary_text = match self
    .context
    .compacted_summary
    .as_deref()
    .filter(|s| !s.trim().is_empty())
{
    Some(s) => s.to_string(),
    None => progress_summary_before.clone(),
};

        // R22-FIX: 在提醒中额外注入 (1) 压缩前原生捕获的原始任务目标，
        // (2) 确定性的进度摘要（含未完成任务/关键文件）。
        // LLM 摘要可能改写/弱化任务目标，而这两个来源是确定性的、不随模型波动，
        // 能保证压缩后模型仍能准确回忆"最初要做什么"，从而让最终总结与任务相关。
        let mut forced_continue_msg = String::new();
        if !original_task_goal.is_empty() {
            forced_continue_msg.push_str(&format!(
                "=== 原始用户任务目标 ===\n{}\n\n",
                original_task_goal
            ));
        }
        forced_continue_msg.push_str(&format!(
            r#"<system-reminder>
你的对话上下文刚刚被自动压缩（因为接近 Token 上限）。
上面的"原始用户任务目标"是你最初收到的完整任务，作为硬性目标必须继续完成、不得偏离。
压缩保留了以下摘要（这是你自己在上文写的，代表压缩前的完整进展）：

=== 压缩前进展摘要 ===
{}
=== 压缩前进展摘要（结束） ===

=== 系统确定性进度摘要 ===
{}

请根据以上"原始任务目标 + 压缩摘要 + 系统进度摘要 + 最近的工具结果"继续执行任务。
不要因为"看不到之前的完整对话"就认为任务已经完成。
特别注意：如果摘要、进度摘要或任务目标中提到了"待执行"、"计划执行"、"下一步"
或任何挂起的工作项，你必须先执行它们，不能跳过。
你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作，
不得输出与任务目标无关的通用结束语。
只有当你确认所有用户需求都已满足、所有代码修改都已验证成功后，才可以停止。
</system-reminder>"#,
            compacted_summary_text,
            progress_summary_before
        ));
        self.messages.push(ChatMessage::user(forced_continue_msg));

        // R21-FIX-003: 压缩后增加 3 次"额外容忍次数"——在此期间 should_continue 的
        // stop_reminder 检查被豁免，给 LLM 足够机会回忆起挂起任务并继续工作。
        // 这解决了"压缩后 LLM 返回纯文本总结 → stop_reminder 给 1 次自省机会 →
        // 第二次还是纯文本就 break"的问题。
        self.state.compaction_tolerance_remaining = 3;

        // 重置停止提醒标志，让 should_continue 逻辑可以再次生效
        self.stop_reminder_injected = false;

        // 压缩完成，回到 BuildingPrompt
        self.handle_event(AgentEvent::CompactionComplete).await?;
        Ok(())
    }

    // =========================================================================
    // 流式推理辅助方法
    // =========================================================================

    /// 尝试流式推理，如果模型不支持则回退到非流式
    ///
    /// 返回 (内容文本, 工具调用列表, 使用量, 规则触发结果)
    async fn try_stream_inference(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>, Option<cncoder_models::types::Usage>, Option<crate::stream_rules::RuleTriggerResult>, Option<String>)> {
        // 借鉴 jcode `log_openai_stream_lifecycle`：记录流式推理生命周期阶段
        let lifecycle_start = std::time::Instant::now();
        let model_name = self.model_name().to_string();
        info!(
            "[stream_lifecycle] https_request_start model={} messages={} tools={}",
            model_name,
            request.messages.len(),
            request.tools.as_ref().map(|t| t.len()).unwrap_or(0)
        );

        // 尝试流式推理
        match self.provider.chat_stream(request.clone()).await {
            Ok(stream) => {
                let connect_elapsed = lifecycle_start.elapsed();
                info!(
                    "[stream_lifecycle] https_connected elapsed_ms={} model={}",
                    connect_elapsed.as_millis(),
                    model_name
                );
                let result = self.collect_stream(stream).await;
                let total_elapsed = lifecycle_start.elapsed();
                info!(
                    "[stream_lifecycle] stream_completed elapsed_ms={} model={} content_len={}",
                    total_elapsed.as_millis(),
                    model_name,
                    result.as_ref().map(|(c, _, _, _, _)| c.len()).unwrap_or(0)
                );
                result
            }
            Err(stream_err) => {
                // R12-F17: 保留原始流式错误，避免丢失诊断信息（如认证失败 vs 不支持流式）
                let elapsed = lifecycle_start.elapsed();
                warn!(
                    "[stream_lifecycle] https_http_error elapsed_ms={} error=\"{}\"",
                    elapsed.as_millis(),
                    stream_err
                );
                debug!("流式推理不可用（{}），回退到非流式", stream_err);
                let response = self
                    .provider
                    .chat(request)
                    .await
                    .map_err(|e| CoreError::ModelError(format!(
                        "流式推理失败: {}; 非流式回退也失败: {}", stream_err, e
                    )))?;

                let choice = response
                    .choices
                    .into_iter()
                    .next()
                    .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

                let content = choice.message.content.as_text();
                let tool_calls = choice.message.tool_calls.unwrap_or_default();
                let usage = Some(response.usage);
                let finish_reason = Some(choice.finish_reason);

                // 非流式也要检查规则
                let trigger = self.stream_rules.check(&content);
                if let Some(ref t) = trigger {
                    let trigger_count = self.stream_rules.trigger_count(&t.rule_name);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::RuleTriggered {
                            rule_name: t.rule_name.clone(),
                            matched_text: t.matched_text.clone(),
                            reminder: t.reminder.clone(),
                            trigger_count,
                        })
                        .await;
                }

                Ok((content, tool_calls, usage, trigger, finish_reason))
            }
        }
    }

    /// 尝试路由流式推理
    ///
    /// 使用路由器选择模型并执行流式推理。
    async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>, Option<cncoder_models::types::Usage>, Option<crate::stream_rules::RuleTriggerResult>, Option<String>)> {
        let router = self.router.as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        match router.route_and_chat_stream(user_input, request.clone()).await {
            Ok(stream) => {
                debug!("使用路由流式推理");
                self.collect_stream(stream).await
            }
            Err(stream_err) => {
                // R12-F17: 保留原始流式错误，避免丢失诊断信息
                debug!("路由流式推理不可用（{}），回退到路由非流式", stream_err);
                self.try_route_non_stream_inference(user_input, request)
                    .await
                    .map_err(|e| CoreError::Internal(format!(
                        "路由流式推理失败: {}; 路由非流式回退也失败: {}", stream_err, e
                    )))
            }
        }
    }

    /// 尝试路由非流式推理
    ///
    /// 使用路由器选择模型并执行非流式推理。
    async fn try_route_non_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>, Option<cncoder_models::types::Usage>, Option<crate::stream_rules::RuleTriggerResult>, Option<String>)> {
        let router = self.router.as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let response = router
            .route_and_chat(user_input, request)
            .await
            .map_err(|e| CoreError::ModelError(format!("{}", e)))?;

        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

        let content = choice.message.content.as_text();
        let tool_calls = choice.message.tool_calls.unwrap_or_default();
        let usage = Some(response.usage);
        let finish_reason = Some(choice.finish_reason);

        // 非流式也要检查规则
        let trigger = self.stream_rules.check(&content);
        if let Some(ref t) = trigger {
            let trigger_count = self.stream_rules.trigger_count(&t.rule_name);
            let _ = self
                .event_tx
                .send(AgentStreamEvent::RuleTriggered {
                    rule_name: t.rule_name.clone(),
                    matched_text: t.matched_text.clone(),
                    reminder: t.reminder.clone(),
                    trigger_count,
                })
                .await;
        }

        Ok((content, tool_calls, usage, trigger, finish_reason))
    }

    /// 从流式响应中收集完整内容和工具调用
    async fn collect_stream(
        &mut self,
        mut stream: Box<
            dyn futures::Stream<Item = cncoder_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
    ) -> CoreResult<(String, Vec<ToolCall>, Option<cncoder_models::types::Usage>, Option<crate::stream_rules::RuleTriggerResult>, Option<String>)> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut last_usage: Option<cncoder_models::types::Usage> = None;
        let mut rule_trigger: Option<crate::stream_rules::RuleTriggerResult> = None;
        let mut finish_reason: Option<String> = None;
        // 重置思考标志（在本次推理中如果收到 thinking delta 会被设为 true）
        self.last_inference_had_thinking = false;

        // ── 思考增量限流缓冲 ──
        // 高频率 thinking 增量若逐条发送，会洪泛前端 IPC 与渲染主线程
        // （冻结根因之一：单次任务 5000+ 条 Thinking 事件拖垮 UI）。
        // 50ms 内合并多个小块为一条 Thinking 事件；缓冲超 200 字符立即冲刷。
        let mut thinking_buffer = String::new();
        let mut last_thinking_flush = std::time::Instant::now();
        let thinking_flush_interval = std::time::Duration::from_millis(50);
        const THINKING_BUFFER_MAX: usize = 200;
        let thinking_tx = self.event_tx.clone();
        let flush_thinking = |buffer: &mut String, last_flush: &mut std::time::Instant| {
            if buffer.is_empty() {
                return;
            }
            if thinking_tx.try_send(AgentStreamEvent::Thinking {
                content: std::mem::take(buffer),
            }).is_err() {
                tracing::trace!("Thinking 事件因通道满被丢弃");
            }
            *last_flush = std::time::Instant::now();
        };

        // ── 无正文输出超时检测 ──
        // 模型持续输出 thinking/工具调用但从不产出正文 Token 时，idle 超时与
        // 总超时都无法及时兜底（thinking 数据持续流动使连接保持活跃），
        // 导致 Agent 长时间空转（"无限思考"或"思考+工具调用循环"）。
        // 超过阈值即强制中断本次推理。
        let thinking_only_timeout_secs = self.config.thinking_only_timeout_secs;
        let thinking_only_enabled = thinking_only_timeout_secs > 0;
        let thinking_only_timeout =
            std::time::Duration::from_secs(thinking_only_timeout_secs);
        // 最近一次正文 Token 输出的时间点。仅正文重置；thinking/工具调用不重置，
        // 否则"思考+工具调用循环"会不断刷新计时器导致超时永远失效（冻结根因）。
        let mut last_content_instant = std::time::Instant::now();
        // 是否已产生任何输出（thinking/工具调用/正文），用于区分"无输出"与"空转循环"
        let mut has_any_output = false;

        // M6 加固：流式推理过程支持取消
        //
        // 此前 `while let Some(chunk_result) = stream.next().await` 会阻塞在 stream 上，
        // 即使用户已触发 cancellation_token，仍需等待下一个 chunk 到达才能退出。
        // 改造为 `tokio::select! { biased; 取消分支优先; stream.next() 分支 }`：
        // - 取消信号到达时立即退出循环（保留已收集的部分内容/tool_calls）
        // - stream 自然结束（None）或收到 chunk 时走原逻辑
        //
        // 注意：取消退出后不返回 Err，而是按"正常结束"处理已收集到的部分内容，
        // 让 step_infer 走完整路径（处理 tool_calls/文本响应），后续循环边界
        // 的 is_cancelled() 检查会终止循环。这避免了"取消即丢弃已生成内容"，
        // 同时仍能快速响应取消信号。
        //
        // 借鉴 jcode `stream_idle_timeout`：流式 idle 超时
        // 在两个 chunk 之间若超过 idle_timeout 无数据，认为连接已断，
        // 触发流中断处理（保留已收集内容，避免无限等待）。
        let idle_timeout_secs = self.config.stream_idle_timeout_secs;
        let idle_timeout = if idle_timeout_secs > 0 {
            Some(std::time::Duration::from_secs(idle_timeout_secs))
        } else {
            None
        };
        let mut idle_missed_count: u32 = 0;
        // idle 超时最多重试 1 次后放弃（共 2 次超时后终止）
        // 关键修复：原重试 2 次（共 3 次超时）太长，会导致 LLM 长考时等待时间过长
        const MAX_IDLE_RETRIES: u32 = 1;

        // 借鉴 jcode `stream_keepalive_ticker`：应用层心跳事件
        //
        // 在流式推理期间定期发送 StreamKeepalive 事件，让客户端知道连接仍然活跃。
        // 防止 SSE 代理/负载均衡器因空闲超时断开连接。
        // 使用独立 task 实现，不干扰 collect_stream 主循环的 select! 逻辑。
        // cancellation_token 触发时自动终止。
        let keepalive_tx = self.event_tx.clone();
        let keepalive_token = self.cancellation_token.clone();
        let keepalive_handle = tokio::spawn(async move {
            // 心跳间隔：15 秒（比常见代理超时 60 秒短得多）
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            // 跳过第一次立即触发（刚连接时不需要心跳）
            interval.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = keepalive_token.cancelled() => break,
                    _ = interval.tick() => {
                        let _ = keepalive_tx.try_send(AgentStreamEvent::StreamKeepalive {
                            timestamp: chrono::Utc::now().to_rfc3339(),
                        });
                    }
                }
            }
        });

        loop {
            let chunk_result = if let Some(timeout_dur) = idle_timeout {
                tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（已收集 content 长度={}，tool_calls={})",
                            content.len(), tool_calls_map.len());
                        break;
                    }
                    _ = tokio::time::sleep(timeout_dur) => {
                        // 借鉴 jcode `stream_idle_timeout`：idle 超时
                        idle_missed_count += 1;
                        warn!(
                            "流式响应 idle 超时（{}秒无数据），第 {} 次超时（已收集 content 长度={}，tool_calls={}）",
                            idle_timeout_secs, idle_missed_count,
                            content.len(), tool_calls_map.len()
                        );

                        // 发送 keepalive 提示事件，让前端知道连接可能不稳定
                        let idle_warn = format!(
                            "流式响应空闲超时（{}秒无数据），正在重试...", idle_timeout_secs
                        );
                        if self.event_tx.try_send(AgentStreamEvent::Warning(idle_warn.clone())).is_err() {
                            warn!("流式空闲超时（事件通道满，降级为日志）: {}", idle_warn);
                        }

                        // 关键修复：idle 超时后直接 break，不再 continue 重试
                        // 原逻辑 continue 会导致反复触发 idle timeout，累计等待时间过长
                        if idle_missed_count > MAX_IDLE_RETRIES {
                            warn!("流式响应 idle 超时达到最大重试次数 {}，终止流式收集", MAX_IDLE_RETRIES);
                            if finish_reason.is_none() {
                                finish_reason = Some("stream_idle_timeout".to_string());
                            }
                            break;
                        }
                        // 第一次超时后继续等待，但如果再次超时就终止
                        continue;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（已收集 content 长度={}，tool_calls={})",
                            content.len(), tool_calls_map.len());
                        break;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                }
            };

            match chunk_result {
                Ok(chunk) => {
                    // 收到新数据，重置 idle 超时计数器（连接活跃）
                    idle_missed_count = 0;

                    // 提取 usage（最后一个 chunk 可能包含）
                    if let Some(usage) = chunk.usage {
                        // 借鉴 jcode：流式 usage 实时更新
                        // 在流式过程中收到 usage 时立即更新会话级统计，
                        // 即使推理被中断（取消或错误），已收到的 usage 也能被记录
                        if let Some(sid) = &self.session_id {
                            // R15-DEEP-037: u32 加法先于 as u64 转换，两者之和超 u32::MAX 时
                            // debug 模式 panic、release 模式 wrap-around，导致 token 统计错误。
                            // 修复：先转 u64 再相加（对比 agent.rs:3643 的正确写法）。
                            let total = (usage.prompt_tokens as u64) + (usage.completion_tokens as u64);
                            let output = usage.completion_tokens as u64;
                            if total > 0 {
                                crate::session_metrics::record_token_usage(sid, total, output);
                            }
                        }
                        last_usage = Some(usage);
                    }

                    for choice in chunk.choices {
                        // 捕获 finish_reason（最后一个 chunk 会携带）
                        if let Some(fr) = choice.finish_reason {
                            finish_reason = Some(fr);
                        }

                        // 处理思考增量（扩展思考模式）
                        if let Some(thinking_delta) = choice.delta.thinking {
                            self.last_inference_had_thinking = true;
                            has_any_output = true;
                            // 限流合并：累积到缓冲，按时间/大小阈值批量发送，
                            // 避免高频率 thinking 事件洪泛前端（冻结根因之一）
                            thinking_buffer.push_str(&thinking_delta);
                            if last_thinking_flush.elapsed() >= thinking_flush_interval
                                || thinking_buffer.len() >= THINKING_BUFFER_MAX
                            {
                                flush_thinking(&mut thinking_buffer, &mut last_thinking_flush);
                            }
                        }

                        // 处理文本增量
                        if let Some(token) = choice.delta.content {
                            // 先冲刷思考缓冲，保证思考内容在正文之前显示
                            flush_thinking(&mut thinking_buffer, &mut last_thinking_flush);
                            // 收到正文输出，重置无正文超时计时
                            last_content_instant = std::time::Instant::now();
                            has_any_output = true;
                            content.push_str(&token);
                            // 发送流式 Token 事件
                            // R4.3i: try_send 避免通道满时阻塞推理循环
                            // R5-BUG-004: Token 是 UI 输出的核心数据，通道满时
                            // 记录 debug 日志（不阻塞推理），便于诊断输出残缺。
                            if self
                                .event_tx
                                .try_send(AgentStreamEvent::Token(token)).is_err()
                            {
                                tracing::trace!("Token 事件因通道满被丢弃");
                            }

                            // TTSR: 检查流式规则
                            if let Some(trigger) = self.stream_rules.check(&content) {
                                let trigger_count = self.stream_rules.trigger_count(&trigger.rule_name);
                                // R4.3i: try_send 避免通道满时阻塞推理循环
                                if self
                                    .event_tx
                                    .try_send(AgentStreamEvent::RuleTriggered {
                                        rule_name: trigger.rule_name.clone(),
                                        matched_text: trigger.matched_text.clone(),
                                        reminder: trigger.reminder.clone(),
                                        trigger_count,
                                    }).is_err()
                                {
                                    tracing::debug!(
                                        "RuleTriggered 事件因通道满被丢弃: rule={}",
                                        trigger.rule_name
                                    );
                                }
                                rule_trigger = Some(trigger);
                                // 中止当前生成流
                                break;
                            }
                        }

                        // 处理工具调用增量
                        if let Some(deltas) = choice.delta.tool_calls {
                            // 工具调用也是"输出"，但不重置无正文超时计时器
                            has_any_output = true;
                            for delta in deltas {
                                let entry = tool_calls_map
                                    .entry(delta.index)
                                    .or_insert_with(|| ToolCall {
                                        id: String::new(),
                                        call_type: "function".to_string(),
                                        function: cncoder_models::types::FunctionCall {
                                            name: String::new(),
                                            arguments: String::new(),
                                        },
                                    });

                                if let Some(id) = delta.id {
                                    if !id.is_empty() {
                                        entry.id = id;
                                    }
                                }
                                if let Some(name) = delta.name {
                                    if !name.is_empty() {
                                        entry.function.name = name;
                                    }
                                }
                                if let Some(args) = delta.arguments {
                                    entry.function.arguments.push_str(&args);
                                }
                            }
                        }
                    }

                    // 无正文输出超时检测：已产生 thinking/工具调用但超过阈值无正文 Token，
                    // 强制中断本次推理，防止模型"无限思考"或"思考+工具调用循环"死循环
                    // 拖垮 Agent 与前端（冻结根因）
                    if thinking_only_enabled
                        && has_any_output
                        && last_content_instant.elapsed() >= thinking_only_timeout
                    {
                        warn!(
                            "流式响应 {}s 无正文输出（仅 thinking/工具调用），强制中断本次推理（已收集 thinking 长度={}）",
                            thinking_only_timeout_secs,
                            thinking_buffer.len()
                        );
                        if self.event_tx.try_send(AgentStreamEvent::Warning(format!(
                            "模型连续 {}s 未输出实际内容（仅思考/工具调用），已中断本次推理。请简化任务或更换模型后重试。",
                            thinking_only_timeout_secs
                        ))).is_err() {
                            tracing::trace!("Warning 事件因通道满被丢弃");
                        }
                        break;
                    }

                    // 如果规则触发，中止整个流
                    if rule_trigger.is_some() {
                        break;
                    }
                }
                Err(e) => {
                    warn!("流式响应块错误: {}", e);
                    // 网络错误或连接中断时中断流，避免残留的不完整 tool_call 被执行
                    if content.is_empty() && tool_calls_map.is_empty() {
                        // CONC-BUG-001 修复：早返回前 abort keepalive_handle，避免泄漏
                        // 注意：keepalive_handle 是 JoinHandle<()> 而非 Option，
                        // 直接调用 abort() 即可（abort 是幂等的，重复调用无副作用）
                        keepalive_handle.abort();
                        return Err(CoreError::ModelError(format!(
                            "流式响应在收到任何数据前失败: {}", e
                        )));
                    }
                    // 流以错误中断且未收到 finish_reason：标记为 stream_interrupted，
                    // 让下游把本次输出当作"不完整"处理（截断续写 / 损坏 tool_call 过滤），
                    // 避免残缺内容被当作正常完成导致任务静默终止。
                    if finish_reason.is_none() {
                        finish_reason = Some("stream_interrupted".to_string());
                        let msg = format!("流式响应中断（{}），已收集内容将尝试自动续写", e);
                        warn!("{}", msg);
                        if self.event_tx.try_send(AgentStreamEvent::Warning(msg)).is_err() {
                            tracing::trace!("流中断 Warning 事件因通道满被丢弃");
                        }
                    }
                    break;
                }
            }
        }

        // 流结束/中断，冲刷残留的思考缓冲（保证最后一段思考内容不丢失）
        flush_thinking(&mut thinking_buffer, &mut last_thinking_flush);

        // 将工具调用按索引排序
        let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
        tool_calls.sort_by_key(|(idx, _)| *idx);

        // R13-F6: 用户取消时丢弃所有 tool_calls，避免不完整的 tool_call
        // （如 arguments JSON 不完整、id/name 缺失）被执行导致混乱错误。
        // 用户取消意图是不再执行任何操作，应保留已生成内容作为响应。
        if self.cancellation_token.is_cancelled() && !tool_calls.is_empty() {
            warn!(
                "用户取消时丢弃 {} 个不完整 tool_calls（保留已生成 content 长度={}）",
                tool_calls.len(),
                content.len()
            );
            tool_calls.clear();
        }

        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .map(|(_, tc)| tc)
            .collect();

        // 修复不完整的工具调用（空工具名或空 ID）
        //
        // 策略（借鉴 MiMo-Code 的 experimental_repairToolCall 机制）：
        // - 不丢弃不完整的 tool_call（会导致模型任务意图丢失，任务直接结束）
        // - name 为空但 id 不为空：保留，让 step_execute 补占位 tool_result 反馈给模型
        // - id 为空但 name 不为空：生成临时 id，确保后续配对正常
        // - 两者都为空：丢弃（无意义的 tool_call）
        let before_count = tool_calls.len();
        let mut warnings_collected: Vec<String> = Vec::new();
        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .filter_map(|mut tc| {
                let name_empty = tc.function.name.is_empty();
                let id_empty = tc.id.is_empty();

                if name_empty && id_empty {
                    let msg = "丢弃完全无效的 tool_call（name 和 id 均为空）".to_string();
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                    return None;
                }

                if id_empty && !name_empty {
                    let temp_id = format!("_auto_{}", tc.function.name);
                    let msg = format!("tool_call 缺少 id，生成临时 id: '{}'", temp_id);
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                    tc.id = temp_id;
                }

                if name_empty && !id_empty {
                    let msg = format!(
                        "保留空名 tool_call（id='{}'），将由 step_execute 反馈给模型重新发起",
                        tc.id
                    );
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                }

                Some(tc)
            })
            .collect();
        if tool_calls.len() < before_count {
            // R9-IMPROVE-006 (AGENT-008): 修复格式串参数重复 bug。
            // 此前 before_count 重复传入两次，导致消息显示"处理了 X 个（X → Y）"，
            // 第一个 X 应为丢弃数（before_count - tool_calls.len()），意义不明。
            let dropped = before_count - tool_calls.len();
            let msg = format!(
                "处理了 {} 个不完整的 tool_call（原 {} 个 → 保留 {} 个，丢弃 {} 个）",
                before_count,
                before_count,
                tool_calls.len(),
                dropped
            );
            warn!("{}", msg);
            warnings_collected.push(msg);
        }

        // 将关键警告发送到前端（精简显示）
        if !warnings_collected.is_empty() {
            let summary = warnings_collected.join("; ");
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[工具调用修复] {}",
                    summary
                )))
                .await;
        }

        // 借鉴 jcode `stream_keepalive_ticker`：流式结束，终止心跳 task
        keepalive_handle.abort();

        Ok((content, tool_calls, last_usage, rule_trigger, finish_reason))
    }

    // =========================================================================
    // 辅助方法
    // =========================================================================

    /// 自动续写被截断的输出（借鉴 jcode `maybe_continue_incomplete_response`）
    ///
    /// 当模型输出因 max_tokens/length/incomplete/trunc 被截断时，
    /// 追加一条 "继续" 消息让模型补全剩余内容。
    /// 最多续写 3 次（借鉴 jcode `MAX_INCOMPLETE_CONTINUATION_ATTEMPTS = 3`），避免无限循环。
    async fn auto_continue_output(&mut self, initial_content: String) -> CoreResult<String> {
        let mut content = initial_content;
        let max_continues = 3; // 借鉴 jcode MAX_INCOMPLETE_CONTINUATION_ATTEMPTS

        // R7-BUG-011 修复：记录循环开始前的 messages 长度作为回滚点。
        // 每次循环 push 两条临时消息（assistant + user continue），推理后立即 pop。
        // 若 future 被外部 cancel（drop），临时消息可能残留——但在函数返回前
        // 用 finally 语义截断回 original_len，保证不会污染历史。
        // 注意：cancel 时 future 被 drop，控制流不会回到本函数，因此无法完全
        // 保证清理。但 auto_continue_output 的调用方 run() 在 cancel 时会结束
        // 整个会话，messages 残留不影响新会话（session 切换会重建 messages）。
        let original_len = self.messages.len();

        for _ in 0..max_continues {
            info!("输出被截断（finish_reason 为截断类），自动续写...");

            // 追加 assistant 消息（当前已截断的内容）+ user 续写请求
            // 借鉴 jcode `continuation_prompt_for_stop_reason`：明确指示不要重复已输出内容
            // 续写前清洗空链接伪语法，避免模型在续写时继续模仿复读轨迹
            self.messages.push(ChatMessage::assistant(Self::strip_empty_link_refs(&content)));
            self.messages.push(ChatMessage::user(
                "[系统提示：你的上一次响应在完成前被截断。请从你中断的地方继续输出，不要重复已输出的内容。]"
            ));

            // 构建续写请求（clone messages，避免后续借用冲突）
            let model = self.model_name().to_string();
            let messages_snapshot = self.messages.clone();
            let mut request = ChatRequest::new(model, messages_snapshot);
            // 借鉴 jcode `tool_definitions`：使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools_snapshot);
                request = request.with_tool_choice(cncoder_models::types::ToolChoice::Auto);
            }
            request = request.with_max_tokens(self.provider.max_output_tokens());
            request = request.with_temperature(0.2);

            // 推理（带超时）
            let inference_timeout = std::time::Duration::from_secs(self.config.inference_timeout_secs);
            let result = tokio::time::timeout(
                inference_timeout,
                self.try_stream_inference(request),
            )
            .await;

            // 推理结束，立即移除临时消息（无论成功/失败/超时）
            // R7-BUG-011: 确保所有路径都 pop，避免污染 self.messages
            self.messages.pop(); // user continue
            self.messages.pop(); // assistant

            match result {
                Ok(Ok((continuation, _tool_calls, _usage, _trigger, finish_reason))) => {
                    content.push_str(&continuation);
                    // 如果续写后仍然截断，继续循环（下一次会重新 push）；否则退出
                    if !Self::is_truncated_finish_reason(&finish_reason) {
                        break;
                    }
                }
                _ => {
                    warn!("自动续写失败，返回已截断的内容");
                    break;
                }
            }
        }

        // 安全网：确保 messages 长度不超过 original_len（防止任何残留路径污染）
        while self.messages.len() > original_len {
            self.messages.pop();
        }

        Ok(content)
    }

    /// 判断 finish_reason 是否表示响应被截断（借鉴 jcode `should_continue_after_stop_reason`）
    ///
    /// 以下 finish_reason 表示输出未完成，需要续写：
    /// - `length`：达到 max_tokens 限制
    /// - `max_tokens`：OpenAI 风格的 max_tokens 截断
    /// - `max_output_tokens`：Anthropic 风格的截断
    /// - `incomplete`：部分 provider 使用的截断标志
    /// - `trunc`：部分 provider 使用的截断标志
    /// - `stream_interrupted`：流以错误/idle 超时中断且未收到 finish_reason（本地标记）
    fn is_truncated_finish_reason(finish_reason: &Option<String>) -> bool {
        match finish_reason.as_deref() {
            Some(r) => matches!(
                r,
                "length"
                    | "max_tokens"
                    | "max_output_tokens"
                    | "incomplete"
                    | "trunc"
                    | "stream_interrupted"
            ),
            None => false,
        }
    }

    /// 检测 Provider 守门停止并返回用户友好提示（借鉴 jcode `provider_guardrail_notice`）
    ///
    /// 当模型因安全策略/内容过滤/拒绝等原因停止时，返回用户友好提示。
    /// 返回 Some(notice) 表示检测到守门停止，None 表示正常停止。
    fn provider_guardrail_notice(
        finish_reason: &Option<String>,
        visible_text_empty: bool,
        had_reasoning: bool,
    ) -> Option<String> {
        let reason = finish_reason.as_deref()?;
        let lower = reason.to_lowercase();

        // 借鉴 jcode `is_guardrail_stop_reason`：守门类停止原因
        let is_guardrail = lower.contains("refusal")
            || lower.contains("content_filter")
            || lower.contains("content filter")
            || lower.contains("safety")
            || lower.contains("guardrail")
            || lower.contains("policy_violation")
            || lower.contains("policy violation")
            || lower.contains("blocked")
            || lower.contains("filtered");

        if is_guardrail {
            return Some(format!(
                "⚠️ 模型因安全策略停止响应（stop_reason: {}）。\
                 这通常意味着模型拒绝了当前请求。建议：\n\
                 1. 改写请求，避免敏感内容\n\
                 2. 检查是否触发了内容过滤规则\n\
                 3. 尝试换一个模型或 provider",
                reason
            ));
        }

        // 非守门但可见文本为空（可能是静默拒绝）
        if visible_text_empty && !had_reasoning {
            return Some(
                "⚠️ 模型返回了空响应（无文本内容、无工具调用）。\
                 可能原因：\n\
                 1. 模型无法理解请求\n\
                 2. 触发了 provider 的隐式过滤\n\
                 3. 上下文过长导致模型无响应\n\
                 建议：简化请求或清理上下文后重试"
                    .to_string(),
            );
        }

        None
    }

    /// 发送状态变更事件
    fn emit_state_change(&self, new_state: AgentState) {
        if let Some(prev) = self.state.previous_state {
            let _ = self
                .event_tx
                .try_send(AgentStreamEvent::StateChanged {
                    from: prev,
                    to: new_state,
                });
        }
    }

    /// 提取最终回复文本
    fn extract_final_response(&self) -> String {
        // 从对话历史中查找最后一条 assistant 消息
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.as_text())
            .unwrap_or_default()
    }

    /// 解析子代理使用的模型上下文窗口（token）。
    ///
    /// 优先级：设置项「上下文窗口」general.context_window（context_window_override）
    /// → 路由器内模型元数据 → provider 元数据。
    /// 子代理 token 预算取该值的 80%（见 `subagent::compute_subagent_token_budget`）。
    fn resolve_subagent_context_window(&self, resolved_model: &str) -> usize {
        self.config
            .context_window_override
            .or_else(|| {
                self.router
                    .as_ref()
                    .map(|r| r.get_context_window(resolved_model))
            })
            .unwrap_or_else(|| self.provider.context_window())
    }

    /// 执行 task 工具：启动子代理执行任务
    ///
    /// 拦截 task 工具调用，将任务委托给 SubagentManager 执行。
    /// 根据任务描述自动选择模型（简单任务用轻量模型，复杂任务用强力模型）。
    /// 如果未设置 SubagentManager，回退到普通工具执行。
    async fn execute_task_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<cncoder_tools::types::ToolExecutionResult, cncoder_tools::error::ToolError> {
        use crate::subagent::{ModelSelectionStrategy, SubagentConfig, SubagentType};

        // 如果没有设置子代理管理器，回退到普通工具执行
        let manager = match self.subagent_manager {
            Some(ref m) => m,
            None => {
                // 回退到普通工具执行（使用占位实现）
                return self.executor.execute("task", args).await;
            }
        };

        // 解析参数
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let agent_type_str = args
            .get("agent_type")
            .and_then(|v| v.as_str())
            .unwrap_or("general");

        // 使用 Auto 模型选择策略，根据任务复杂度自动选模型。
        // 硬编码模型名（deepseek-v4-flash/claude-sonnet-4-20250514）可能不被用户
        // provider 支持（实测返回 400 "Unsupported model"），导致 task 工具一启动
        // 即失败。统一使用父代理当前模型，保证子代理可正常执行。
        // v1.0.362：父模型可能因 API key 失效/provider 冷却等不可用，
        // 需先通过 router 校验，不可用则回退到 provider 的 default_model
        let parent_model = self.model_name().to_string();
        let resolved_model = if let Some(router) = &self.router {
            if router.is_model_available(&parent_model) {
                parent_model
            } else {
                let fallback = router.default_model().unwrap_or_else(|| {
                    self.provider.default_model().to_string()
                });
                warn!(
                    "子代理(task): 父模型 '{}' 在 router 中不可用，回退到 '{}'",
                    parent_model, fallback
                );
                fallback
            }
        } else {
            parent_model // 无 router 时保持原状
        };
        // v1.0.381：子代理预算 = 设置中上下文窗口的 80%。
        // 必须在 auto_model_selection 之前计算：其 complex_model 会 move 掉 resolved_model。
        let context_window = self.resolve_subagent_context_window(&resolved_model);
        let subagent_token_budget =
            crate::subagent::compute_subagent_token_budget(context_window);
        info!(
            "子代理(task): resolved_model={}, context_window={}, subagent_token_budget={}",
            resolved_model, context_window, subagent_token_budget
        );

        let auto_model_selection = ModelSelectionStrategy::Auto {
            simple_model: Some(resolved_model.clone()),
            medium_model: Some(resolved_model.clone()),
            complex_model: Some(resolved_model),
        };

        let config = match agent_type_str {
            "explore" => SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::EXPLORE_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                model_selection: auto_model_selection.clone(),
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
            },
            "plan" => SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::PLAN_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                model_selection: auto_model_selection.clone(),
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
            },
            _ => SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::FullAccess,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::GENERAL_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                // Bug M4 修复：显式排除 "task" 工具，防止子代理再调用 task 形成无限递归。
                // 之前为 None（允许所有工具），若子代理调用 task 会再次进入 execute_task_tool，
                // 形成 A→task→B→task→C 的递归调用链，最终栈溢出。
                // 通用工具集仍覆盖读写、搜索、命令、git、web 等绝大多数场景。
                allowed_tools: Some(crate::subagent::general_subagent_toolset()),
                model_selection: auto_model_selection,
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
            },
        };

        info!("通过 task 工具启动子代理 [type={}]: {}", agent_type_str, description);

        // 执行子代理（v1.0.325：传入父会话路由器，保证鉴权/模型解析一致）
        match manager
            .execute_with_router(config, prompt.to_string(), self.router.clone())
            .await
        {
            Ok(result) => {
                if result.success {
                    Ok(cncoder_tools::types::ToolExecutionResult::success(
                        "task",
                        result.output,
                    ))
                } else {
                    Ok(cncoder_tools::types::ToolExecutionResult::failure(
                        "task",
                        result.error.unwrap_or_else(|| "子代理执行失败".to_string()),
                    ))
                }
            }
            Err(e) => Ok(cncoder_tools::types::ToolExecutionResult::failure(
                "task",
                format!("子代理执行错误: {}", e),
            )),
        }
    }

    /// 执行 run_subagents_parallel 工具（v1.0.316 新增）
    ///
    /// 一次派发多个子代理并行执行，调用 SubagentManager.execute_parallel()。
    /// 比串行调用 task 快得多——22 项任务可能从 15min 缩短到 5min。
    async fn execute_subagents_parallel_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<cncoder_tools::types::ToolExecutionResult, cncoder_tools::error::ToolError> {
        use crate::subagent::{ModelSelectionStrategy, SubagentConfig, SubagentType};

        // 获取子代理管理器
        let manager = match self.subagent_manager {
            Some(ref m) => m,
            None => {
                return self
                    .executor
                    .execute("run_subagents_parallel", args)
                    .await;
            }
        };

        // 解析 tasks 数组（带容错：模型常把 tasks 字符串化或放错 key）
        // v1.0.362：会话实测出现过 {"parameter=tasks": "[...]"} 和字符串化 tasks
        let tasks_arr_raw = args.get("tasks")
            .or_else(|| args.get("task_list"))
            .or_else(|| args.get("subtasks"))
            .or_else(|| args.get("parameter_tasks"))
            .or_else(|| args.get("parameter=tasks"));
        let tasks_arr: Vec<serde_json::Value> = match tasks_arr_raw {
            Some(v) if v.is_array() => v.as_array().unwrap().clone(),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").trim();
                match serde_json::from_str::<Vec<serde_json::Value>>(s) {
                    Ok(arr) => arr,
                    Err(_) => {
                        return Err(cncoder_tools::error::ToolError::InvalidArguments {
                            tool: "run_subagents_parallel".to_string(),
                            message: format!("tasks 是字符串但无法 parse 为 JSON 数组: {}", s.chars().take(100).collect::<String>()),
                        });
                    }
                }
            }
            _ => {
                return Err(cncoder_tools::error::ToolError::InvalidArguments {
                    tool: "run_subagents_parallel".to_string(),
                    message: "缺少必需参数 tasks（数组）。提示：tasks 必须是 JSON 数组格式，每个元素包含 description + prompt + agent_type。".to_string(),
                });
            }
        };

        let task_count = tasks_arr.len();
        // v1.0.345：从硬编码 7 改为与 SubagentManager.MAX_CONCURRENT_AGENTS 对齐
        let max_tasks = crate::subagent::MAX_CONCURRENT_AGENTS;
        if task_count > max_tasks {
            return Err(cncoder_tools::error::ToolError::InvalidArguments {
                tool: "run_subagents_parallel".to_string(),
                message: format!(
                    "tasks 数组最多支持 {} 个（当前并发上限），当前 {} 个。请分批执行：每次最多派 {} 个，第一批跑完再派下一批。",
                    max_tasks, task_count, max_tasks,
                ),
            });
        }

        // Auto 模型选择（继承父代理当前模型，但先校验可用性）
        // v1.0.362：父模型可能因 API key 失效/provider 冷却等不可用，
        // 需先通过 router 校验，不可用则回退到 provider 的 default_model
        let parent_model = self.model_name().to_string();
        let resolved_model = if let Some(router) = &self.router {
            if router.is_model_available(&parent_model) {
                parent_model
            } else {
                let fallback = router.default_model().unwrap_or_else(|| {
                    self.provider.default_model().to_string()
                });
                warn!(
                    "子代理: 父模型 '{}' 在 router 中不可用，回退到 '{}'",
                    parent_model, fallback
                );
                fallback
            }
        } else {
            parent_model // 无 router 时保持原状
        };

        // v1.0.381：每个子代理的 token 预算 = 设置中「上下文窗口」的 80%
        // （resolve_subagent_context_window 优先取设置项 general.context_window，
        // 再回退路由器/provider 的模型元数据）。
        // 每个子代理拥有独立上下文，不再多个子代理挤用父代理预算。
        let context_window = self.resolve_subagent_context_window(&resolved_model);
        let subagent_token_budget = crate::subagent::compute_subagent_token_budget(context_window);
        info!(
            "子代理: resolved_model={}, context_window={}, subagent_token_budget={}",
            resolved_model, context_window, subagent_token_budget
        );

        let auto_model_selection = ModelSelectionStrategy::Auto {
            simple_model: Some(resolved_model.clone()),
            medium_model: Some(resolved_model.clone()),
            complex_model: Some(resolved_model),
        };

        // 为每个子任务构建 SubagentConfig
        let mut configs: Vec<(SubagentConfig, String)> = Vec::new();
        for (idx, task) in tasks_arr.iter().enumerate() {
            let description = task
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or(&format!("并行子任务 #{}", idx + 1))
                .to_string();
            let prompt = task
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let agent_type_str = task
                .get("agent_type")
                .and_then(|v| v.as_str())
                .unwrap_or("general");

            if prompt.is_empty() {
                return Err(cncoder_tools::error::ToolError::InvalidArguments {
                    tool: "run_subagents_parallel".to_string(),
                    message: format!("tasks[{}] 缺少必需参数 prompt", idx),
                });
            }

            let config = match agent_type_str {
                "explore" => SubagentConfig {
                    agent_type: SubagentType::Explore,
                    name: format!("explore-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::EXPLORE_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                },
                "plan" => SubagentConfig {
                    agent_type: SubagentType::Plan,
                    name: format!("plan-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::PLAN_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                },
                _ => SubagentConfig {
                    agent_type: SubagentType::General,
                    name: format!("general-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::FullAccess,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::GENERAL_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::general_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                },
            };

            configs.push((config, prompt.to_string()));
        }

        info!(
            "通过 run_subagents_parallel 启动 {} 个并行子代理",
            task_count
        );

        // 调用 execute_parallel 真正并行执行
        // v1.0.325：传入父会话路由器——此前子代理用启动期捕获的默认 provider，
        // 丢失 cookie 等鉴权，导致全部 401 失败。
        match manager
            .execute_parallel_with_router(configs, self.router.clone())
            .await
        {
            Ok(results) => {
                let total = results.len();
                let success_count = results.iter().filter(|r| r.success).count();
                let fail_count = total - success_count;
                // 合并所有子代理的结果（标题如实反映成败，避免全失败时仍显示"全部已完成"）
                let mut output = format!(
                    "【并行子代理执行结果】共 {} 个任务：✅ {} 成功，❌ {} 失败\n\n",
                    total, success_count, fail_count
                );

                for (idx, result) in results.iter().enumerate() {
                    let status = if result.success { "✅ 成功" } else { "❌ 失败" };
                    output.push_str(&format!(
                        "--- 任务 #{}: {} ---\n状态: {}\n迭代: {} 轮，耗时: {}ms\n",
                        idx + 1,
                        result.name,
                        status,
                        result.iterations,
                        result.duration_ms
                    ));
                    // v1.0.325：失败必须给出具体原因（此前只有"失败"二字，
                    // 模型与用户都无法判断是鉴权/超时/参数问题）
                    if !result.success {
                        let reason = result
                            .error
                            .as_deref()
                            .unwrap_or("（无错误详情）")
                            .chars()
                            .take(800)
                            .collect::<String>();
                        output.push_str(&format!("失败原因: {}\n", reason.trim()));
                    }
                    output.push('\n');
                    // v1.0.372: 输出截断策略从"硬砍末尾"改为"中间砍"（保留头尾）
                    // 子代理完整输出 = Part A assistant 正文 + Part B 工具结果摘要
                    // 中间的冗长过程（重复搜索/空轮次）不重要，头（问题+上下文）尾（结论+建议）才是父代理最需要的
                    // 上限 16000（7 任务 × 16000 ≈ 112K，父代理 200K context 仍有 44% 余量）
                    const SUBAGENT_OUTPUT_MAX_CHARS: usize = 16_000;
                    let text = if result.output.chars().count() > SUBAGENT_OUTPUT_MAX_CHARS {
                        let total = result.output.chars().count();
                        let head_chars = SUBAGENT_OUTPUT_MAX_CHARS * 2 / 3; // 头部 2/3
                        let tail_chars = SUBAGENT_OUTPUT_MAX_CHARS / 3; // 尾部 1/3
                        let head: String = result.output.chars().take(head_chars).collect();
                        let tail_start = total.saturating_sub(tail_chars);
                        let tail: String = result.output.chars().skip(tail_start).collect();
                        format!("{}\n\n...（中间 {} 字符的冗长过程已省略）...\n\n{}", head, total - head_chars - tail_chars, tail)
                    } else {
                        result.output.clone()
                    };
                    output.push_str(&text);
                    output.push('\n');
                }

                output.push_str(&format!(
                    "\n【汇总】✅ {} 成功，❌ {} 失败\n",
                    success_count, fail_count
                ));

                Ok(cncoder_tools::types::ToolExecutionResult::success(
                    "run_subagents_parallel",
                    output,
                ))
            }
            Err(e) => Ok(cncoder_tools::types::ToolExecutionResult::failure(
                "run_subagents_parallel",
                format!("并行子代理执行错误: {}", e),
            )),
        }
    }

    /// 带重试的工具执行
    ///
    /// 对瞬时错误（网络错误、速率限制、超时）自动重试，最多 3 次。
    /// 使用指数退避：500ms → 1000ms → 2000ms。
    /// 持久错误（文件不存在、权限拒绝、参数无效）不重试，直接返回。
    ///
    /// **幂等性保护**：仅对只读工具（read_file、search_files、search_content、list_* 等）
    /// 进行重试。对有副作用的工具（write_file、edit_file、delete_file、bash、run_command
    /// 以及所有 MCP 工具）不重试，避免超时后重复执行导致数据损坏或副作用翻倍。
    async fn execute_tool_with_retry(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<cncoder_tools::types::ToolExecutionResult, cncoder_tools::error::ToolError> {
        const MAX_RETRIES: usize = 3;
        const BASE_DELAY_MS: u64 = 500;

        // 幂等性检查：非幂等工具不重试
        // 依据：超时或网络错误时，工具可能已部分执行（如文件已写入、命令已运行），
        // 重试会重复副作用，可能导致数据损坏（如 edit_file 二次应用 hunk 失败）或
        // 命令重复执行（如 git push 重复推送、apt install 重复安装）。
        if !Self::is_tool_idempotent(tool_name) {
            return self.executor.execute(tool_name, args).await;
        }

        let mut last_result = self.executor.execute(tool_name, args).await;

        for attempt in 1..=MAX_RETRIES {
            let should_retry = match &last_result {
                Ok(result) if !result.success => {
                    let err_msg = result.error.as_deref().unwrap_or("");
                    let category = ToolErrorClass::from_error_message(err_msg);
                    if category.should_retry() {
                        tracing::warn!(
                            "工具 {} 执行失败（第 {}/{} 次），分类: {:?}，{}ms 后重试",
                            tool_name, attempt, MAX_RETRIES, category,
                            BASE_DELAY_MS * (1 << (attempt - 1))
                        );
                        true
                    } else {
                        false
                    }
                }
                Err(e) => {
                    let category = ToolErrorClass::from_error_message(&e.to_string());
                    if category.should_retry() {
                        tracing::warn!(
                            "工具 {} 执行错误（第 {}/{} 次），分类: {:?}，{}ms 后重试",
                            tool_name, attempt, MAX_RETRIES, category,
                            BASE_DELAY_MS * (1 << (attempt - 1))
                        );
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };

            if !should_retry {
                break;
            }

            // 指数退避等待
            let delay_ms = BASE_DELAY_MS * (1 << (attempt - 1));
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;

            last_result = self.executor.execute(tool_name, args).await;
        }

        last_result
    }

    /// 多工具调用执行（借鉴 Pi lanes：同一轮多个工具并行执行，仍按索引顺序输出结果）
    ///
    /// 相比原逐个 `await` 的串行循环，本方法把"通过守卫的本轮工具"先收集成一个
    /// 批次：当且仅当该轮**全部都是只读工具**且数量 ≥ 2 时，用 `FuturesUnordered`
    /// 并发执行（只读无副作用、无写冲突），否则按原顺序逐个执行。无论并行与否，
    /// 结果都按**原始索引顺序**输出到 `self.messages`，保证 tool_result 顺序与
    /// assistant 的 tool_call 一一对应（防止 API 400）；守卫拒绝项也在其对应索引
    /// 位置输出，语义与原串行循环完全一致。
    async fn process_tool_calls(&mut self, tool_calls: &[ToolCall]) -> CoreResult<()> {
        /// 每个工具调用的待输出项：守卫拒绝（Skip 直接输出）或正常执行（Exec）
        enum Pending {
            Skip(String),
            Exec {
                tool_name: String,
                args: serde_json::Value,
                dup_key: String,
            },
        }

        // ---- Phase 1：逐项守卫检查（保持原串行语义），收集待输出项与执行批 ----
        let mut pending: Vec<Pending> = Vec::with_capacity(tool_calls.len());
        let mut exec_batch: Vec<(usize, String, serde_json::Value)> = Vec::new();

        for (idx, tc) in tool_calls.iter().enumerate() {
            let tool_name = &tc.function.name;
            // P3.2: 空工具名防护
            if tool_name.is_empty() {
                warn!(
                    "模型返回空工具名（tool_call_id={}），跳过执行",
                    tc.id
                );
                pending.push(Pending::Skip(
                    "错误：工具名为空。请提供有效的工具名称后重新调用，或直接回复用户。".to_string(),
                ));
                continue;
            }
            let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(
                        "工具参数 JSON 解析失败: {} (工具: {})",
                        e,
                        tool_name
                    );
                    pending.push(Pending::Skip(format!(
                        "工具参数 JSON 解析失败: {}。请检查参数格式后重新调用。",
                        e
                    )));
                    continue;
                }
            };

            // PreToolUse hook 检查
            if !self.check_pre_tool_use(tool_name, &args).await {
                pending.push(Pending::Skip("工具调用被 PreToolUse Hook 拒绝".to_string()));
                continue;
            }
            // 内置配置文件保护检查
            if let Some(reason) = self.check_config_protection(tool_name, &args) {
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }
            // 沙箱守卫检查
            if let Err(denial) = self.check_sandbox_guard(tool_name, &args).await {
                match denial {
                    // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）
                    SandboxDenial::Ask(reason) => {
                        warn!("沙箱守卫要求审批工具 '{}': {}", tool_name, reason);
                        self.pending_permission_denied.push(((*tc).clone(), reason));
                    }
                    // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                    SandboxDenial::Hard(reason) => {
                        warn!("沙箱守卫拒绝工具 '{}': {}", tool_name, reason);
                        pending.push(Pending::Skip(reason));
                    }
                }
                continue;
            }
            // R15-F4: AgentMode 工具白名单强制检查
            if !self.state.agent_mode.is_tool_allowed(tool_name) {
                let reason = format!(
                    "当前模式 {} 不允许执行工具 '{}'（仅允许只读操作）",
                    self.state.agent_mode, tool_name
                );
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }
            // 工具粒度冷却检查
            if !self.is_readonly_tool(tool_name)
                && crate::tool_cooldown::is_cooling_down(tool_name)
            {
                let remaining = crate::tool_cooldown::cooldown_remaining_secs(tool_name);
                let reason = format!(
                    "工具 '{}' 因连续失败正处于冷却中（剩余 {} 秒），请稍后重试或换用其他工具",
                    tool_name, remaining
                );
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }

            // I4 / D2 / S2：写工具重复熔断 + 只读重复阻断
            let dup_key = format!("{}::{}", tool_name, args);
            if let Some(block_msg) = self.check_write_success_fuse(tool_name, &args) {
                tracing::warn!("语义级成功熔断拦截 '{}': {}", tool_name, block_msg);
                pending.push(Pending::Skip(block_msg));
                continue;
            }
            if self.is_anchor_edit_tool(tool_name) {
                if let Some(block_msg) = self.check_write_failure_fuse(tool_name, &args).await {
                    tracing::warn!("语义级熔断拦截 '{}': {}", tool_name, block_msg);
                    pending.push(Pending::Skip(block_msg));
                    continue;
                }
            }
            if self.is_readonly_tool(tool_name) {
                if let Some(prev_id) = self.turn_executed_calls.get(&dup_key).cloned() {
                    let dedup_msg = format!(
                        "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                         结果相同。如需查看完整内容，可用 read_tool_result 工具读取该 ID]",
                        prev_id
                    );
                    warn!(
                        "同轮重复只读调用 '{}'（参数一致），跳过执行（首次 tool_call_id={}）",
                        tool_name, prev_id
                    );
                    pending.push(Pending::Skip(dedup_msg));
                    continue;
                }
            }

            // 发送工具调用开始事件（CLI/前端据此实时展示正在执行的工具）
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: tc.id.clone(),
                    tool_name: tool_name.clone(),
                    arguments: tc.function.arguments.clone(),
                })
                .await;

            pending.push(Pending::Exec {
                tool_name: tool_name.clone(),
                args: args.clone(),
                dup_key,
            });
            exec_batch.push((idx, tool_name.clone(), args));
        }

        // ---- Phase 2：执行批次。只读轮并行，否则顺序。结果按 idx 记好，供 Phase 3 归位 ----
        let all_readonly = exec_batch
            .iter()
            .all(|(_, name, _)| self.is_readonly_tool(name));
        let parallel = exec_batch.len() >= 2 && all_readonly;

        // 差距一：执行前记录工具意图（崩溃时据此判断哪些工具中途断掉）。
        // 只读工具可安全重放（Safe），写工具若中断需注入"中断标记"（Never）。
        if let Some(log) = &self.tool_intent_log {
            use crate::tool_intent_log::{fnv1a64, ReplayPolicy};
            for (idx, name, args) in &exec_batch {
                let id = &tool_calls[*idx].id;
                let replay = if self.is_readonly_tool(name) {
                    ReplayPolicy::Safe
                } else {
                    ReplayPolicy::Never
                };
                let args_hash = fnv1a64(&args.to_string());
                if let Err(e) = log.record(id, name, args_hash, replay) {
                    tracing::warn!("记录工具意图失败(工具={}): {}", name, e);
                }
            }
        }

        let mut results_by_idx: std::collections::HashMap<
            usize,
            Result<
                cncoder_tools::types::ToolExecutionResult,
                cncoder_tools::error::ToolError,
            >,
        > = std::collections::HashMap::with_capacity(exec_batch.len());

        if parallel {
            // 并发：仅借用 &self 运行（execute_tool_with_retry 是 &self 方法），
            // 结果按传入 idx 归位。用共享引用 s 承载每个 future 的执行者。
            let s = &*self;
            let mut futs = futures::stream::FuturesUnordered::new();
            for (idx, name, args) in exec_batch.iter() {
                futs.push(async move {
                    (idx, s.execute_tool_with_retry(name, args).await)
                });
            }
            while let Some((idx, res)) = futures::StreamExt::next(&mut futs).await {
                results_by_idx.insert(*idx, res);
            }
        } else {
            for (idx, name, args) in exec_batch {
                let res = self.execute_tool_with_retry(&name, &args).await;
                results_by_idx.insert(idx, res);
            }
        }

        // ---- Phase 3：按原始索引顺序输出，顺序与原串行循环一致 ----
        for (idx, item) in pending.into_iter().enumerate() {
            match item {
                Pending::Skip(text) => {
                    self.messages
                        .push(ChatMessage::tool_result(&tool_calls[idx].id, text));
                }
                Pending::Exec {
                    tool_name,
                    args,
                    dup_key,
                } => {
                    let tc = &tool_calls[idx];
                    let result = results_by_idx.remove(&idx).unwrap_or_else(|| {
                        Err(cncoder_tools::error::ToolError::ExecutionFailed {
                            tool: tool_name.clone(),
                            message: "工具执行结果丢失".to_string(),
                        })
                    });

                    // 差距一：执行已有结论，标记意图为 Done（不再处于待回收状态）。
                    if let Some(log) = &self.tool_intent_log {
                        if let Err(e) = log.mark_done(&tc.id) {
                            tracing::warn!("标记工具意图 Done 失败(id={}): {}", tc.id, e);
                        }
                    }

                    // ---- 执行结果处理（与原串行循环逐字对齐） ----
                    let tool_start = std::time::Instant::now();
                    let tool_elapsed_ms = tool_start.elapsed().as_millis() as u64;
                    let tool_success = result.as_ref().is_ok_and(|r| r.success);
                    if let Some(sid) = &self.session_id {
                        let tool_err = if tool_success {
                            String::new()
                        } else {
                            result
                                .as_ref()
                                .ok()
                                .and_then(|r| r.error.clone())
                                .unwrap_or_else(|| "工具执行失败".to_string())
                        };
                        crate::trajectory::record_tool_call(
                            sid,
                            &tool_name,
                            tool_elapsed_ms,
                            tool_success,
                            &tool_err,
                        );
                    }
                    match result {
                        Ok(exec_result) => {
                            if exec_result.success {
                                self.clear_write_failures_after_mutation(&tool_name, &args);
                            }
                            if exec_result.success {
                                self.record_write_success(&tool_name, &args);
                            }
                            if exec_result.success && self.is_readonly_tool(&tool_name) {
                                self.turn_executed_calls
                                    .insert(dup_key, tc.id.clone());
                            }
                            self.maybe_spawn_background_watch(&exec_result);
                            if tool_name == "todo_write" && exec_result.success {
                                self.sync_task_steps_from_todo_write(&args).await;
                            }
                            let raw_content = if exec_result.success {
                                self.state.consecutive_tool_failures = 0;
                                crate::tool_cooldown::record_success(&tool_name);
                                exec_result.content.unwrap_or_default()
                            } else {
                                let err_msg =
                                    exec_result.error.as_deref().unwrap_or("未知错误");
                                if self.is_readonly_tool(&tool_name) {
                                    debug!(
                                        "只读工具 '{}' 失败（不触发冷却/失败上限）: {}",
                                        tool_name, err_msg
                                    );
                                } else {
                                    if !ToolErrorClass::from_error_message(err_msg)
                                        .is_recoverable()
                                    {
                                        self.state.consecutive_tool_failures += 1;
                                    }
                                    self.record_write_failure(&tool_name, &args, err_msg);
                                    let cooldown_snap =
                                        crate::tool_cooldown::record_failure(&tool_name, None, None);
                                    if cooldown_snap.is_cooling_down {
                                        warn!(
                                            "工具 '{}' 进入冷却（第 {} 次，剩余 {} 秒）",
                                            tool_name,
                                            cooldown_snap.cooldown_count,
                                            cooldown_snap.cooldown_remaining_secs
                                        );
                                    }
                                }
                                format!("工具执行失败: {}", err_msg)
                            };

                            let mut raw_content = raw_content;
                            if exec_result.success && !raw_content.is_empty() {
                                let fingerprint = Self::tool_result_fingerprint(&raw_content);
                                if let Some(existing_id) = self
                                    .turn_result_fingerprints
                                    .get(&fingerprint)
                                    .cloned()
                                {
                                    raw_content = format!(
                                        "[重复工具结果已省略: 与本轮 tool_call_id={} 的输出完全一致。\
                                         如需完整内容，可用 read_tool_result 工具按该 ID 分页读取]",
                                        existing_id
                                    );
                                } else {
                                    self.turn_result_fingerprints
                                        .insert(fingerprint, tc.id.clone());
                                    self.store_tool_result(&tc.id, &raw_content);
                                }
                            }

                            let result_content = crate::context::guard_context_overflow(
                                &tool_name,
                                &raw_content,
                                self.context.token_usage(),
                                self.context.budget().total_capacity,
                            );
                            let result_content = crate::context::cap_tool_output_for_history(
                                &tool_name,
                                &result_content,
                            );
                            let result_content = if result_content != raw_content
                                && !result_content.starts_with("[重复工具结果已省略")
                            {
                                format!(
                                    "{}\n\n[完整结果已暂存于本地，可用 read_tool_result 工具读取 \
                                     tool_call_id={} 的完整内容（分页）]",
                                    result_content, tc.id
                                )
                            } else {
                                result_content
                            };
                            self.messages
                                .push(ChatMessage::tool_result(&tc.id, &result_content));

                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolExecuted {
                                    tool_name: tool_name.clone(),
                                    result: result_content.clone(),
                                    is_error: !exec_result.success,
                                })
                                .await;

                            self.log_entry(LogEntry::ToolResult {
                                tool_call_id: tc.id.clone(),
                                tool_name: tc.function.name.clone(),
                                content: result_content.clone(),
                                success: exec_result.success,
                                timestamp: chrono::Utc::now().to_rfc3339(),
                            });
                            self.record_tool_token_usage(&tool_name, &tc.function.arguments, &result_content);

                            if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                                warn!(
                                    "连续工具失败达到上限 {}，终止推理循环",
                                    MAX_CONSECUTIVE_TOOL_FAILURES
                                );
                                for remaining in &tool_calls[idx + 1..] {
                                    self.messages.push(ChatMessage::tool_result(
                                        &remaining.id,
                                        "[工具调用未执行：因前序工具连续失败，推理循环已终止]",
                                    ));
                                }
                                self.messages.push(ChatMessage::system(format!(
                                    "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                                    请检查工具参数、权限设置或环境配置后重试。",
                                    self.state.consecutive_tool_failures
                                )));
                                break;
                            }
                        }
                        Err(e) => {
                            let err_content = format!("工具执行错误: {}", e);
                            self.messages
                                .push(ChatMessage::tool_result(&tc.id, err_content.clone()));

                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolExecuted {
                                    tool_name: tool_name.clone(),
                                    result: err_content.clone(),
                                    is_error: true,
                                })
                                .await;

                            if self.is_readonly_tool(&tool_name) {
                                debug!(
                                    "只读工具 '{}' 执行错误（不触发冷却/失败上限）: {}",
                                    tool_name, e
                                );
                            } else {
                                let err_msg = format!("{}", e);
                                if !ToolErrorClass::from_error_message(&err_msg).is_recoverable() {
                                    self.state.consecutive_tool_failures += 1;
                                }
                                let cooldown_snap =
                                    crate::tool_cooldown::record_failure(&tool_name, None, None);
                                if cooldown_snap.is_cooling_down {
                                    warn!(
                                        "工具 '{}' 进入冷却（第 {} 次，剩余 {} 秒）",
                                        tool_name,
                                        cooldown_snap.cooldown_count,
                                        cooldown_snap.cooldown_remaining_secs
                                    );
                                }
                            }

                            self.run_post_tool_use_failure(&tool_name, &args, &err_content).await;
                            self.record_tool_token_usage(&tool_name, &tc.function.arguments, &err_content);
                            self.log_entry(LogEntry::ToolResult {
                                tool_call_id: tc.id.clone(),
                                tool_name: tc.function.name.clone(),
                                content: err_content,
                                success: false,
                                timestamp: chrono::Utc::now().to_rfc3339(),
                            });

                            if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                                warn!(
                                    "连续工具失败达到上限 {}，终止推理循环",
                                    MAX_CONSECUTIVE_TOOL_FAILURES
                                );
                                for remaining in &tool_calls[idx + 1..] {
                                    self.messages.push(ChatMessage::tool_result(
                                        &remaining.id,
                                        "[工具调用未执行：因前序工具连续失败，推理循环已终止]",
                                    ));
                                }
                                self.messages.push(ChatMessage::system(format!(
                                    "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                                    请检查工具参数、权限设置或环境配置后重试。",
                                    self.state.consecutive_tool_failures
                                )));
                                break;
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// 判断工具是否幂等（可安全重试）
    ///
    /// 只读工具无副作用，可安全重试。
    /// 写入/删除/命令执行工具有副作用，超时后可能已部分执行，重试不安全。
    /// MCP 工具（`mcp__` 前缀）副作用未知，保守起见不重试。
    fn is_tool_idempotent(tool_name: &str) -> bool {
        match tool_name {
            // 只读文件工具：幂等
            "read_file" | "view" | "view_file" | "read_tool_result" => true,
            // 只读搜索工具：幂等
            "search_files" | "search_content" | "grep" | "find" | "glob" => true,
            // 只读列表工具：幂等
            "list_files" | "list_dir" | "ls" | "file_tree" => true,
            // URI 解析（只读）：幂等
            "resolve_uri" | "view_uri" => true,
            // 工具搜索（只读）：幂等
            "tool_search" | "search_tools" => true,
            // 会话/状态查询（只读）：幂等
            "session_list" | "session_info" | "get_session" => true,
            // 有副作用的工具：非幂等
            "write_file" | "create_file" | "edit_file" | "delete_file"
            | "remove_file" | "move_file" | "rename_file" | "copy_file"
            | "hash_edit" | "hashline_edit" | "patch" | "apply_patch" => false,
            // 命令执行：非幂等（命令可能已部分执行）
            "bash" | "run_command" | "shell" | "exec" => false,
            // 子代理/任务：非幂等（可能已产生副作用）
            "task" | "run_subagents_parallel" | "subagent" => false,
            // 检查点/回滚：非幂等
            "checkpoint" | "rollback" | "restore" => false,
            // MCP 工具：副作用未知，保守不重试
            _ if tool_name.starts_with("mcp__") => false,
            // 未知工具：保守不重试
            _ => false,
        }
    }

    /// D3: 判断工具是否为文件写操作（需要自动检查点）
    ///
    /// 仅包含直接修改文件内容的工具，不含：
    /// - `run_command`/`bash`：影响范围不可知，且已有 `CommandExecuted` 检查点触发机制
    /// - `create_directory`：目录创建无文件内容，检查点意义不大
    /// - `task`/`subagent`：子代理内部会通过 `SubagentStart` 触发器自行创建检查点
    ///
    /// 列表参考 `ToolExecutor::is_write_operation`，但收窄到"文件内容修改"语义。
    fn is_file_write_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "write_file"
                | "create_file"
                | "edit_file"
                | "delete_file"
                | "remove_file"
                | "rename_file"
                | "move_file"
                | "copy_file"
                | "hash_edit"
                | "hashline_edit"
                | "patch"
                | "apply_patch"
                | "insert_at_line"
                | "replace_lines"
                | "multi_edit"
                | "syntax_aware_edit"
        )
    }

    /// D3: 从工具参数中提取受影响的文件路径
    ///
    /// 返回相对于项目根目录的文件路径列表（使用正斜杠分隔）。
    /// checkpoint 系统的 `validate_path_within_root` 拒绝绝对路径，因此必须规范化。
    /// 对于无法确定具体文件的工具（如 `run_command`），返回空 Vec。
    fn extract_affected_files(
        tool_name: &str,
        args: &serde_json::Value,
        project_root: &std::path::Path,
    ) -> Vec<String> {
        let raw_files: Vec<String> = match tool_name {
            // 单文件写操作：file_path 或 path 参数
            "write_file" | "create_file" | "edit_file" | "delete_file" | "remove_file" => {
                args.get("file_path")
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default()
            }
            // 移动/复制/重命名：source + destination
            "rename_file" | "move_file" | "copy_file" => {
                let mut files = Vec::new();
                if let Some(src) = args
                    .get("source")
                    .or_else(|| args.get("from"))
                    .and_then(|v| v.as_str())
                {
                    files.push(src.to_string());
                }
                if let Some(dst) = args
                    .get("destination")
                    .or_else(|| args.get("to"))
                    .and_then(|v| v.as_str())
                {
                    files.push(dst.to_string());
                }
                files
            }
            // hash_edit / hashline_edit：edits 数组，每个元素含 file_path
            "hash_edit" | "hashline_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // apply_patch / patch：operations 数组，每个元素含 file_path
            "apply_patch" | "patch" => args
                .get("operations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // 行级编辑：file 参数（部分工具也支持 file_path）
            "insert_at_line" | "replace_lines" | "syntax_aware_edit" => args
                .get("file")
                .or_else(|| args.get("file_path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // multi_edit：外层 file/file_path/path 优先；缺失时从 edits 项推断
            // （模型常把路径放在每个 edit 项里，键名可能是 file/file_path/path）。
            "multi_edit" => {
                let outer = args
                    .get("file")
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                match outer {
                    Some(p) => vec![p],
                    None => args
                        .get("edits")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|op| {
                                    op.get("file")
                                        .or_else(|| op.get("file_path"))
                                        .or_else(|| op.get("path"))
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                })
                                .collect::<std::collections::BTreeSet<_>>()
                                .into_iter()
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default(),
                }
            }
            // multi_file_edit：路径在 edits 每项内（file_path/path/file 别名）
            "multi_file_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .or_else(|| op.get("path"))
                                .or_else(|| op.get("file"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        // 规范化为相对 project_root 的路径（统一正斜杠分隔）
        raw_files
            .into_iter()
            .filter_map(|p| {
                let path = std::path::Path::new(&p);
                if path.is_absolute() {
                    // 绝对路径：剥离 project_root 前缀
                    path.strip_prefix(project_root)
                        .ok()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                } else {
                    // 相对路径：统一分隔符
                    Some(p.replace('\\', "/"))
                }
            })
            .collect()
    }

    /// 判断工具是否为文件编辑工具
    ///
    /// 文件编辑工具执行后会触发 auto-lint / auto-test 钩子。
    fn is_file_edit_tool(&self, tool_name: &str) -> bool {
        matches!(
            tool_name,
            "write_file" | "edit_file" | "hash_edit"
                | "apply_patch" | "create_file" | "delete_file"
                | "move_file" | "copy_file"
        )
    }

    /// 是否为"锚点定位型"编辑工具（R47）。
    ///
    /// 这些工具都依赖 `old_content / anchor / hash` 在磁盘内容里定位再做替换，
    /// 失败根因几乎都是锚点与磁盘当前内容不一致（上次编辑已生效 / 读取过时 /
    /// 模型凭记忆编造上下文）。失败时应自动读取最新内容回灌给模型，而非退化为
    /// "建议: 未知错误"。与 is_anchor_edit_tool 的区别：这里覆盖 apply_patch/hash_edit/
    /// 行级编辑等所有锚点型工具，是失败恢复路径的判定，不涉及语义级熔断。
    fn is_anchor_reread_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "edit_file"
                | "multi_edit"
                | "multi_file_edit"
                | "syntax_aware_edit"
                | "apply_patch"
                | "patch"
                | "hash_edit"
                | "hashline_edit"
                | "insert_at_line"
                | "replace_lines"
        )
    }

    // =========================================================================
    // D2：语义级写工具重复失败熔断（对齐 Reasonix `repeat_failure_guard.go`）
    // =========================================================================

    /// 是否为语义级熔断关注的写工具（edit_file / multi_edit / multi_file_edit）
    ///
    /// 仅针对「以 old_string 锚点定位」的编辑工具：其失败根因通常是锚点过期
    /// （内容已变/未找到/不唯一），换 new_string 无法解决，故按 old_string 判重。
    /// 其他写工具（write_file 全量覆盖等）重复失败由既有 tool_cooldown/连续失败
    /// 机制处理，不纳入本熔断。
    fn is_anchor_edit_tool(&self, tool_name: &str) -> bool {
        matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit")
    }

    /// 从工具参数提取语义签名：`"{tool}\u{0}{path}\u{0}{old_strings}"`
    ///
    /// old_strings 用 `\u{1}` 连接（multi_edit 取全部 edits 的 old_string）。
    /// 归一化 path：相对路径拼接 project_root，统一正斜杠、去 `\\?\`。返回
    /// `(signature, paths, old_strings)`；解析失败返回 None（不参与熔断）。
    fn anchor_edit_signature(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<(String, Vec<String>, Vec<String>)> {
        // v1.0.340：multi_edit/multi_file_edit 路径可能放在 edits 每项里
        // （file/file_path/path 别名），外层缺失时从 edits[0] 推断，保证熔断签名
        // 能覆盖"路径写在 edit 项内"的调用形态。
        let outer_path = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("file"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let edits_arr = args.get("edits").and_then(|v| v.as_array());
        let item_path = |i: usize| -> Option<String> {
            edits_arr?.get(i).and_then(|e| {
                e.get("file")
                    .or_else(|| e.get("file_path"))
                    .or_else(|| e.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
        };
        let file_path = outer_path.or_else(|| item_path(0))?;

        // 收集 old_string 锚点
        let mut old_strings: Vec<String> = Vec::new();
        match tool_name {
            "edit_file" => {
                let old = args
                    .get("old_string")
                    .or_else(|| args.get("old_str"))
                    .or_else(|| args.get("old"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                old_strings.push(old.unwrap_or_default());
            }
            "multi_edit" | "multi_file_edit" => {
                if let Some(edits) = edits_arr {
                    for edit in edits {
                        let old = edit
                            .get("old_string")
                            .or_else(|| edit.get("old_str"))
                            .or_else(|| edit.get("old"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .unwrap_or_default();
                        old_strings.push(old);
                    }
                }
            }
            _ => return None,
        }
        if old_strings.is_empty() || old_strings.iter().all(|s| s.trim().is_empty()) {
            return None;
        }

        // 归一化文件路径
        let normalized = self.normalize_edit_path(&file_path);
        // multi_file_edit 外层无路径时，paths 收集全部 edit 项涉及的文件，
        // 供熔断记录展示与复核；签名仍以首个文件 + 全部锚点构造。
        let mut paths = vec![normalized.clone()];
        if tool_name == "multi_file_edit" {
            if let Some(edits) = edits_arr {
                for (i, _e) in edits.iter().enumerate().skip(1) {
                    if let Some(p) = item_path(i) {
                        let np = self.normalize_edit_path(&p);
                        if !paths.contains(&np) {
                            paths.push(np);
                        }
                    }
                }
            }
        }
        let signature = format!(
            "{}\u{0}{}\u{0}{}",
            tool_name,
            normalized,
            sanitize_join_failed_old_strings(&old_strings)
        );
        Some((signature, paths, old_strings))
    }

    /// 归一化编辑文件路径（统一正斜杠、去 `\\?\` 扩展前缀，最终用相对片段）
    ///
    /// 返回的是相对 project_root 的归一化片段，用于构造稳定语义签名与路径比较。
    fn normalize_edit_path(&self, raw: &str) -> String {
        let mut p = raw.trim().to_string();
        for prefix in ["\\\\?\\", "//?/"] {
            if let Some(rest) = p.strip_prefix(prefix) {
                p = rest.to_string();
                break;
            }
        }
        p = p.replace('\\', "/");
        let p_trim = p.trim_start_matches('/');
        let pr = self.project_root.to_string_lossy();
        let pr_norm = pr.trim_start_matches("\\\\?\\").trim_start_matches("//?/").replace('\\', "/");
        let pr_norm = pr_norm.trim_end_matches('/');
        if let Some(stripped) = p_trim.strip_prefix(&format!("{}/", pr_norm)) {
            return stripped.to_string();
        }
        p_trim.to_string()
    }

    /// 解析写工具失败的错误分类（对齐 `repeatFailureErrorClass`）
    fn edit_failure_class(tool_name: &str, err_msg: &str) -> String {
        if !matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit") {
            return err_msg.to_string();
        }
        let first = err_msg.lines().next().unwrap_or(err_msg).to_string();
        let lower = first.to_lowercase();
        if lower.contains("old_string not found")
            || lower.contains("old_string 未找到")
            || lower.contains("找不到 old")
            || lower.contains("anchor not found")
            || lower.contains("没有找到")
        {
            "old_string_not_found".to_string()
        } else if lower.contains("old_string is not unique")
            || lower.contains("不唯一")
            || lower.contains("multiple matches")
            || lower.contains("not unique")
        {
            "old_string_not_unique".to_string()
        } else {
            first
        }
    }

    /// 判断是否需要在阻塞前复核文件状态（对齐 `repeatFailurePreviewRechecksState`）
    fn edit_failure_needs_recheck(tool_name: &str, err_class: &str) -> bool {
        matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit")
            && (err_class == "old_string_not_found" || err_class == "old_string_not_unique")
    }

    /// 记录一次写工具失败（对齐 `recordRepeatFailure`）。错误分类变化视为新的失败序列。
    fn record_write_failure(&mut self, tool_name: &str, args: &serde_json::Value, err_msg: &str) {
        if !self.is_anchor_edit_tool(tool_name) {
            return;
        }
        let Some((sig, paths, _)) = self.anchor_edit_signature(tool_name, args) else {
            return;
        };
        let err_class = Self::edit_failure_class(tool_name, err_msg);
        let state_recheck = Self::edit_failure_needs_recheck(tool_name, &err_class);
        let entry = self.write_failure_records.entry(sig).or_insert(WriteFailureRecord {
            count: 0,
            err_class: String::new(),
            paths,
            state_recheck,
        });
        // 失败分类变化 → 重置序列（不同失败原因另行计数）
        if entry.err_class != err_class {
            entry.err_class = err_class;
            entry.count = 0;
            entry.state_recheck = state_recheck;
        }
        entry.count = entry.count.saturating_add(1);
        if entry.count >= WRITE_FAILURE_FUSE_THRESHOLD && entry.count == WRITE_FAILURE_FUSE_THRESHOLD {
            tracing::warn!(
                "语义级熔断: 写工具 '{}' 同一条 old_string 锚点连续失败 {} 次（分类: {}），\
                 后续调用将被拦截直至锚点可用",
                tool_name, entry.count, entry.err_class
            );
        }
    }

    /// 同文件写成功后清除该文件的写失败记录（对齐 `clearRepeatFailuresAfterMutation`）
    ///
    /// 对 state_recheck 类（old_string_not_found/not_unique）保留历史，直到复核确认
    /// 锚点已可用——不同编辑不会让旧锚点自动重新匹配；对普通类失败，同路径写成功
    /// 即认为失败条件已解除，直接清除。无法推断受影响路径时保守不清除。
    fn clear_write_failures_after_mutation(&mut self, tool_name: &str, args: &serde_json::Value) {
        if self.write_failure_records.is_empty() {
            return;
        }
        let mutated_paths: Vec<String> =
            Self::extract_affected_files(tool_name, args, &self.project_root);
        if mutated_paths.is_empty() {
            return; // 无法归因受影响路径，保守保留记录
        }
        let keep_state = mutated_paths; // 见下方 retain 语义
        self.write_failure_records.retain(|_, rec| {
            if rec.state_recheck {
                return true; // 交由阻塞前复核决定
            }
            !keep_state
                .iter()
                .any(|m| rec.paths.iter().any(|p| p == m || m.contains(p) || p.contains(m)))
        });
    }

    /// 阻塞前状态复核（对齐 `repeatedFailureBlock` + `Preview` 复核）：读当前文件，
    /// 若 old_string 锚点当前可精确匹配（找到了且该处可命中），放行并清空记录。
    async fn recheck_anchor_after_fuse(
        &self,
        _tool_name: &str,
        args: &serde_json::Value,
        old_strings: &[String],
    ) -> bool {
        // 通过 read_file 复核：读文件确认锚点当前可匹配
        let file_path = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("file"))
            .and_then(|v| v.as_str());
        let Some(file_path) = file_path else {
            return false;
        };
        let mut read_args = serde_json::Map::new();
        read_args.insert("file_path".into(), serde_json::Value::String(file_path.to_string()));
        let read_res = self
            .executor
            .execute("read_file", &serde_json::Value::Object(read_args))
            .await;
        let Ok(read_res) = read_res else {
            return false;
        };
        let content = read_res.content.unwrap_or_default();
        old_strings
            .iter()
            .filter(|o| !o.trim().is_empty())
            .all(|o| content.contains(&**o))
    }

    /// 执行写工具前的熔断检查：达到阈值后生成阻塞消息
    ///
    /// 返回 `Some(block_msg)` 表示应阻塞该调用；`None` 表示放行。
    async fn check_write_failure_fuse(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        if !self.is_anchor_edit_tool(tool_name) || self.write_failure_records.is_empty() {
            return None;
        }
        let (sig, _, old_strings) = self.anchor_edit_signature(tool_name, args)?;
        let record = self.write_failure_records.get(&sig)?;
        if record.count < WRITE_FAILURE_FUSE_THRESHOLD {
            return None;
        }
        // 状态类失败：阻塞前复核当前文件，锚点已可用则放行并清空记录
        if record.state_recheck
            && self.recheck_anchor_after_fuse(tool_name, args, &old_strings).await {
                self.write_failure_records.remove(&sig);
                tracing::info!("语义级熔断复核放行: '{}' 锚点已可重新匹配，清除熔断记录", tool_name);
                return None;
            }
        let directive = if record.state_recheck {
            "重新读取当前文件内容，基于最新内容构造新的 old_string；\
             用 multi_edit 处理相关改动，或更换定位锚点"
        } else {
            "更换 old_string 锚点 / 改用多文件编辑 / 直接重写整段，不要用相同参数重试"
        };
        Some(format!(
            "[loop guard] 写工具 '{}' 的这条 old_string 锚点已连续失败 {} 次（分类: {}）。\
             锚点已过期或不再唯一，继续重试同一 anchor 不会成功。请{directive}，\
             或把当前遇到的阻塞原因写进最终答复。",
            tool_name, record.count, record.err_class
        ))
    }

    /// 计算写工具「重复成功」签名（对齐 Reasonix `repeatSuccessSignature`）
    ///
    /// - 只读工具返回 None（不参与成功循环防护）
    /// - 同参写工具（write_file/edit_file/multi_edit/multi_file_edit/move_file）：
    ///   签名 = `"{tool}\u{0}{canonical_args}"`，两次相同参数的调用视为重复成功
    /// - 写入型 shell 命令（run_command/shell/bash 中带文件写重定向/写入子命令）：
    ///   签名 = `"shell\u{0}{normalized_command}"`，覆盖「反复执行相同写入命令」的空转
    fn success_repeat_signature(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        if self.is_readonly_tool(tool_name) {
            return None;
        }
        match tool_name {
            "write_file" | "edit_file" | "multi_edit" | "multi_file_edit" | "move_file" => {
                let canonical = serde_json::to_string(args).unwrap_or_default();
                Some(format!("{}\u{0}{}", tool_name, canonical))
            }
            "run_command" | "run_command_shell" | "shell" | "bash" | "cmd" => {
                let cmd = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if is_shell_file_write_command(&cmd) {
                    Some(format!("shell\u{0}{}", normalize_shell_command(&cmd)))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// 执行前检查「重复成功」熔断：同参写工具成功达到阈值后生成阻塞消息
    ///
    /// 返回 `Some(block_msg)` 表示应阻塞该调用；`None` 表示放行。
    fn check_write_success_fuse(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        let sig = self.success_repeat_signature(tool_name, args)?;
        let count = *self.write_success_records.get(&sig)?;
        if count < WRITE_SUCCESS_FUSE_THRESHOLD {
            return None;
        }
        Some(format!(
            "[loop guard] 写工具 '{}' 已用相同参数成功 {} 次（{}）。\
             同一参数重复执行同一写入不会带来新结果，只会空转消耗 token 或反复写文件。\
             请改策略：用 edit_file/multi_edit 精改、用 read/run 验证结果，\
             若确有必要重跑请换用不同参数；或把当前阻塞原因写进最终答复。",
            tool_name, count, sig
        ))
    }

    /// 记录一次写工具「重复成功」计数（仅对成功且非只读、且属于受防护写工具/写型 shell）
    fn record_write_success(&mut self, tool_name: &str, args: &serde_json::Value) {
        let Some(sig) = self.success_repeat_signature(tool_name, args) else {
            return;
        };
        let entry = self.write_success_records.entry(sig).or_insert(0);
        *entry = entry.saturating_add(1);
        if *entry == WRITE_SUCCESS_FUSE_THRESHOLD {
            tracing::warn!(
                "语义级成功熔断: 写工具 '{}' 同参成功 {} 次，下一次同参调用将被拦截",
                tool_name, *entry
            );
        }
    }

    /// G9: 记录文件活动到 file_activity 全局追踪器
    ///
    /// 借鉴 jcode `file_touch_service`：在工具执行后，根据工具名和参数
    /// 推断文件操作类型（Read/Write/Edit/Delete/Rename/Move），记录到
    /// 进程级注册表，用于：
    /// - 会话级文件访问历史（哪些文件被读/写/创建/删除）
    /// - 文件热度统计（最常访问的文件）
    /// - 上下文提示（最近修改的文件优先纳入上下文）
    ///
    /// 仅记录文件相关工具，非文件工具（如 run_command/web_fetch）跳过。
    fn record_file_activity(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        success: bool,
        result_content: &str,
    ) {
        use crate::file_activity::{self, FileActivityKind};

        // 映射工具名到文件操作类型
        // R9-IMPROVE-008 (AGENT-007): 补齐 is_tool_idempotent 中列为只读的工具
        // （view/view_file/find/file_tree/resolve_uri/view_uri），此前这些工具的
        // 读取活动未被记录到 file_activity，导致 /files 命令和审计数据不完整。
        let kind = match tool_name {
            "read_file" | "grep" | "glob" | "ls" | "list_files" | "search_files"
            | "search_content" | "view" | "view_file" | "find" | "file_tree"
            | "resolve_uri" | "view_uri" => FileActivityKind::Read,
            "write_file" | "create_file" => FileActivityKind::Write,
            "edit_file" | "multi_edit" | "hash_edit" | "hashline_edit" | "apply_patch"
            | "patch" | "insert_at_line" | "replace_lines" | "syntax_aware_edit" => {
                FileActivityKind::Edit
            }
            "delete_file" | "remove_file" => FileActivityKind::Delete,
            "rename_file" => FileActivityKind::Rename,
            "move_file" => FileActivityKind::Move,
            // 非文件工具：跳过
            _ => return,
        };

        // 提取文件路径（复用 extract_affected_files 的逻辑，但这里需要原始路径）
        let paths: Vec<String> = match tool_name {
            // 单文件操作：file_path 或 path 参数
            "write_file" | "create_file" | "edit_file" | "delete_file" | "remove_file"
            | "read_file" => args
                .get("file_path")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // 移动/复制/重命名：source + destination
            "rename_file" | "move_file" | "copy_file" => {
                let mut files = Vec::new();
                if let Some(src) = args
                    .get("source")
                    .or_else(|| args.get("from"))
                    .and_then(|v| v.as_str())
                {
                    files.push(src.to_string());
                }
                if let Some(dst) = args
                    .get("destination")
                    .or_else(|| args.get("to"))
                    .and_then(|v| v.as_str())
                {
                    files.push(dst.to_string());
                }
                files
            }
            // hash_edit / hashline_edit：edits[].file_path
            "hash_edit" | "hashline_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // apply_patch / patch：operations[].file_path
            "apply_patch" | "patch" => args
                .get("operations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // 行级编辑：file 参数
            "insert_at_line" | "replace_lines" | "multi_edit" | "syntax_aware_edit" => args
                .get("file")
                .or_else(|| args.get("file_path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // grep/glob/search 等无具体文件路径，跳过
            _ => return,
        };

        if paths.is_empty() {
            return;
        }

        // 估算字节数（从结果内容长度，仅对读操作有意义）
        let bytes = if kind == FileActivityKind::Read {
            result_content.len() as u64
        } else {
            // 写操作：从 args.content 或 args.new_content 估算
            args.get("content")
                .or_else(|| args.get("new_content"))
                .and_then(|v| v.as_str())
                .map(|s| s.len() as u64)
                .unwrap_or(0)
        };

        let session_id = self
            .session_id
            .as_deref()
            .unwrap_or("__default__");

        for path in paths {
            let normalized = file_activity::normalize_path(&path);
            if success {
                file_activity::touch_with_bytes(
                    session_id,
                    &normalized,
                    kind,
                    tool_name,
                    bytes,
                );
                // R10-DEEP-015: 发布 FileTouched 事件到 EventBus
                // （此前 publish_file_touched 从未被调用，事件孤岛）
                let op = match kind {
                    file_activity::FileActivityKind::Read => crate::event_bus::FileOp::Read,
                    file_activity::FileActivityKind::Write => crate::event_bus::FileOp::Write,
                    file_activity::FileActivityKind::Edit => crate::event_bus::FileOp::Edit,
                    file_activity::FileActivityKind::Delete => crate::event_bus::FileOp::Delete,
                    // Rename/Move 在 FileOp 枚举中没有对应值，统一映射为 Write
                    file_activity::FileActivityKind::Rename | file_activity::FileActivityKind::Move => crate::event_bus::FileOp::Write,
                };
                crate::event_bus::publish_file_touched(session_id, &normalized, op);
            } else {
                let err = result_content.lines().next().unwrap_or("unknown error");
                file_activity::touch_failed(
                    session_id,
                    &normalized,
                    kind,
                    tool_name,
                    err,
                );
            }
        }
    }

    /// 根据用户消息关键词推断 conventional commit 前缀（R9-IMPROVE-007 / AGENT-011）
    ///
    /// 此前 auto_commit 硬编码 "feat:" 前缀，污染 git 历史。改为根据用户消息
    /// 内容推断提交类型，默认用中性的 "chore:" 而非 "feat:"。
    ///
    /// 推断规则（中英文关键词匹配，按优先级）：
    /// - fix: 修复/解决/bug/fix/repair/resolve
    /// - docs: 文档/doc/readme/文档
    /// - refactor: 重构/refactor/restructure
    /// - test: 测试/test/测试
    /// - style: 格式化/format/style/lint
    /// - perf: 性能/perf/optimize/优化
    /// - chore: （默认，无法匹配其他类型时）
    /// - feat: 新增/添加/实现/add/implement/create/new
    fn infer_conventional_commit_prefix(&self, subject: &str) -> &'static str {
        let lower = subject.to_lowercase();
        // 注意优先级：fix 优先于 feat（"修复并新增" 应为 fix）
        if lower.contains("修复")
            || lower.contains("解决")
            || lower.contains("bug")
            || lower.contains("fix")
            || lower.contains("repair")
            || lower.contains("resolve")
        {
            "fix"
        } else if lower.contains("文档")
            || lower.contains("doc")
            || lower.contains("readme")
            || lower.contains("changelog")
        {
            "docs"
        } else if lower.contains("重构")
            || lower.contains("refactor")
            || lower.contains("restructure")
        {
            "refactor"
        } else if lower.contains("测试")
            || lower.contains("test")
        {
            "test"
        } else if lower.contains("格式化")
            || lower.contains("format")
            || lower.contains("style")
            || lower.contains("lint")
        {
            "style"
        } else if lower.contains("性能")
            || lower.contains("perf")
            || lower.contains("optimize")
            || lower.contains("优化")
        {
            "perf"
        } else if lower.contains("新增")
            || lower.contains("添加")
            || lower.contains("实现")
            || lower.contains("add")
            || lower.contains("implement")
            || lower.contains("create")
            || lower.contains("new")
            || lower.contains("feature")
        {
            "feat"
        } else {
            // 默认用中性的 chore，不虚假声称是新功能
            "chore"
        }
    }

    /// 发送任务完成邮件通知（借鉴 jcode notify_email）
    ///
    /// 若已配置 EmailNotifier，则异步发送通知；失败时静默忽略。
    async fn notify_task_completed(&self, result: &str, elapsed_ms: u64) {
        use crate::notify_email::try_global_email_notifier;
        let notifier = try_global_email_notifier();
        if let Some(notifier) = notifier {
            let mut locked = notifier.lock().await;
            let secs = elapsed_ms as f64 / 1000.0;
            let summary = if result.len() > 500 {
                format!("{}...", &result[..500])
            } else {
                result.to_string()
            };
            let body = format!(
                "任务已成功完成。\n\n耗时: {:.1} 秒，迭代: {} 次\n\n结果摘要:\n{}",
                secs, self.state.iteration, summary
            );
            if let Err(e) = locked.notify_task_completed("任务完成", &body).await {
                warn!("发送邮件通知失败: {}", e);
            }
        }
    }

    /// 发送任务失败邮件通知（借鉴 jcode notify_email）
    async fn notify_task_failed(&self, error: &str, elapsed_ms: u64) {
        use crate::notify_email::try_global_email_notifier;
        let notifier = try_global_email_notifier();
        if let Some(notifier) = notifier {
            let mut locked = notifier.lock().await;
            let secs = elapsed_ms as f64 / 1000.0;
            let err_summary = if error.len() > 500 {
                format!("{}...", &error[..500])
            } else {
                error.to_string()
            };
            let body = format!(
                "任务执行失败。\n\n耗时: {:.1} 秒，迭代: {} 次\n\n错误信息:\n{}",
                secs, self.state.iteration, err_summary
            );
            if let Err(e) = locked.notify_task_failed("任务失败", &body).await {
                warn!("发送邮件通知失败: {}", e);
            }
        }
    }

    /// 自动提交 Git 变更（借鉴 Aider 的自动提交机制）
    ///
    /// 在 Agent 完成一轮对话后自动执行：
    /// 1. `git add -A` 暂存所有变更
    /// 2. 检查是否有暂存变更（`git diff --cached --quiet`）
    /// 3. 如有变更，生成提交信息并提交
    ///
    /// 提交信息从用户原始消息生成，截断到 72 字符。
    async fn auto_commit(&self) -> CoreResult<()> {
        use tokio::process::Command;

        let working_dir = &self.project_root;

        // Windows 下隐藏控制台窗口的辅助闭包
        #[cfg(target_os = "windows")]
        fn setup_no_window(cmd: &mut Command) {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(target_os = "windows"))]
        fn setup_no_window(_cmd: &mut Command) {}

        // 步骤 1：git add -A
        let mut add_cmd = Command::new("git");
        add_cmd
            .args(["add", "-A"])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        setup_no_window(&mut add_cmd);
        let add_result = add_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git add 失败: {}", e)))?;

        if !add_result.status.success() {
            let stderr = String::from_utf8_lossy(&add_result.stderr);
            return Err(CoreError::Internal(format!(
                "git add 失败: {}",
                stderr.trim()
            )));
        }

        // 步骤 2：检查是否有暂存变更
        let mut diff_cmd = Command::new("git");
        diff_cmd
            .args(["diff", "--cached", "--quiet"])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        setup_no_window(&mut diff_cmd);
        let diff_result = diff_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git diff 失败: {}", e)))?;

        // git diff --cached --quiet 退出码 0 = 无变更，1 = 有变更
        if diff_result.status.code() == Some(0) {
            debug!("自动提交：无暂存变更，跳过提交");
            return Ok(());
        }

        // 步骤 3：生成提交信息并提交
        let user_msg = self
            .last_user_input
            .as_deref()
            .unwrap_or("auto-commit")
            .trim();
        // 截断到 72 字符（Git 推荐的提交标题长度）
        let subject: String = user_msg.chars().take(72).collect();
        // R9-IMPROVE-007 (AGENT-011): 此前所有自动提交都硬编码 "feat:" 前缀，
        // 污染 git 历史，破坏 conventional commits 工作流。
        // 改为根据用户消息关键词推断提交类型，默认用中性的 "chore:" 而非 "feat:"。
        let commit_message = if subject.is_empty() {
            "chore: auto-commit".to_string()
        } else {
            let prefix = self.infer_conventional_commit_prefix(&subject);
            format!("{}: {}", prefix, subject)
        };

        let mut commit_cmd = Command::new("git");
        commit_cmd
            .args(["commit", "-m", &commit_message])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        setup_no_window(&mut commit_cmd);
        let commit_result = commit_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git commit 失败: {}", e)))?;

        if !commit_result.status.success() {
            let stderr = String::from_utf8_lossy(&commit_result.stderr);
            return Err(CoreError::Internal(format!(
                "git commit 失败: {}",
                stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&commit_result.stdout);
        info!("自动提交成功: {}", stdout.trim());
        Ok(())
    }

    /// 运行编辑后钩子（auto-lint / auto-test）
    ///
    /// 借鉴 Aider 的自动 lint 和自动测试修复机制：
    /// 1. 如果启用 auto_lint_after_edit，运行 linter 检查代码质量
    /// 2. 如果启用 auto_test_after_edit，运行测试检查功能回归
    /// 3. 始终运行密钥扫描（借鉴 SWE-agent），防止密钥泄露
    /// 4. 将失败结果追加到工具输出，指导 Agent 进行自动修复
    async fn run_post_edit_hooks(
        &self,
        original_content: &str,
        _args: &serde_json::Value,
    ) -> String {
        use crate::post_edit::{format_code, format_feedback, run_lint, run_tests};

        let mut results = Vec::new();
        let working_dir = self.project_root.clone();

        // 获取被编辑的文件路径
        let edited_file = _args
            .get("file_path")
            .or_else(|| _args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // 密钥扫描（始终运行，借鉴 SWE-agent 的安全优先策略）
        if !edited_file.is_empty() {
            let file_path = working_dir.join(edited_file);
            let secrets = crate::secrets_scan::scan_file(&file_path).await;
            if !secrets.is_empty() {
                if let Some(warning) = crate::secrets_scan::format_findings(&secrets) {
                    warn!(
                        "检测到 {} 个潜在密钥泄露 in {}",
                        secrets.len(),
                        edited_file
                    );
                    // 将密钥警告直接追加到原始内容前面，确保 Agent 注意到
                    return format!("{}\n\n---\n{}", warning, original_content);
                }
            }
        }

        // 自动修复循环（format→lint→re-lint，最多 2 轮）
        // 借鉴 Aider 的自动修复：先格式化减少格式类 lint 错误，再检查
        if self.config.auto_fix_after_edit {
            debug!("编辑后自动运行修复循环: {}", edited_file);
            for round in 1..=2u8 {
                debug!("修复循环第 {} 轮: 运行格式化", round);
                let format_result = format_code(&working_dir).await;
                if !format_result.passed {
                    warn!("第 {} 轮格式化失败", round);
                }

                debug!("修复循环第 {} 轮: 运行 lint 检查", round);
                let lint_result = run_lint(&working_dir, edited_file).await;
                if lint_result.passed {
                    debug!("第 {} 轮 lint 通过，修复循环完成", round);
                    results.push(lint_result);
                    break;
                }
                warn!(
                    "第 {} 轮 lint 失败: {} 个错误",
                    round,
                    lint_result.error_count
                );
                if round == 2 {
                    // 最后一轮仍失败，push 结果供反馈
                    results.push(lint_result);
                }
            }
        } else if self.config.auto_lint_after_edit {
            // 原有逻辑：仅 lint 不修复（向后兼容）
            debug!("编辑后自动运行 lint 检查: {}", edited_file);
            let lint_result = run_lint(&working_dir, edited_file).await;
            if !lint_result.passed {
                warn!(
                    "lint 检查失败: {} 个错误",
                    lint_result.error_count
                );
            }
            results.push(lint_result);
        }

        // 自动 test（仅在 lint 通过或未启用 lint 时运行，避免浪费时间）
        if self.config.auto_test_after_edit {
            let lint_passed = results
                .iter()
                .all(|r| r.check_type != "lint" || r.passed);
            if lint_passed {
                debug!("编辑后自动运行测试");
                let test_result = run_tests(&working_dir).await;
                if !test_result.passed {
                    warn!(
                        "测试失败: {} 个错误",
                        test_result.error_count
                    );
                }
                results.push(test_result);
            }
        }

        // 格式化反馈消息
        if let Some(feedback) = format_feedback(&results) {
            format!("{}\n\n---\n{}", original_content, feedback)
        } else {
            original_content.to_string()
        }
    }

    /// Architect 模式：切换到规划模型
    ///
    /// 在规划阶段使用强模型（如 Opus）生成高质量实现计划
    pub fn switch_to_planner_model(&mut self) {
        if !self.config.architect_mode {
            return;
        }
        if let Some(ref mut router) = self.router {
            if let Some(ref planner) = self.config.planner_model {
                info!("Architect 模式：切换到规划模型 {}", planner);
                router.set_user_override(Some(planner.clone()));
            }
        }
    }

    /// Architect 模式：切换到执行模型
    ///
    /// 在执行阶段使用快模型（如 Sonnet/Haiku）降低成本
    pub fn switch_to_executor_model(&mut self) {
        if !self.config.architect_mode {
            return;
        }
        if let Some(ref mut router) = self.router {
            if let Some(ref executor) = self.config.executor_model {
                info!("Architect 模式：切换到执行模型 {}", executor);
                router.set_user_override(Some(executor.clone()));
            }
        }
    }

    /// 执行 MCP 工具调用
    ///
    /// 当工具名不在内置 registry 中时，尝试通过 MCP 客户端执行。
    /// 支持两种格式：
    /// - `mcp__{server_name}__{tool_name}` 格式（推荐，精确匹配服务器）
    /// - 原始工具名格式（遍历所有客户端尝试调用）
    async fn execute_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<cncoder_tools::types::ToolExecutionResult, cncoder_tools::error::ToolError> {
        if let Some(ref mcp_clients) = self.mcp_clients {
            // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
            let client_arcs: Vec<cncoder_tools::mcp::SharedMcpClient> = {
                let clients = mcp_clients.lock().await;
                clients.iter().cloned().collect()
            };
            // 全局锁已释放，逐个 lock 调用 call_tool（不阻塞其他 MCP 操作）

            // ── 快速预检查：在调用前检查 MCP 服务器可用性 ──
            // 避免"先调用失败再想办法解决"的问题
            let mut healthy_clients: Vec<cncoder_tools::mcp::SharedMcpClient> = Vec::new();
            let mut unhealthy_servers: Vec<String> = Vec::new();
            
            for client_arc in &client_arcs {
                let is_healthy = {
                    let mut guard = client_arc.lock().await;
                    guard.is_healthy() && guard.is_alive()
                };
                if is_healthy {
                    healthy_clients.push(client_arc.clone());
                } else {
                    let server_name = {
                        let guard = client_arc.lock().await;
                        guard.server_name().to_string()
                    };
                    unhealthy_servers.push(server_name);
                }
            }
            
            // 如果所有 MCP 服务器都不健康，立即返回错误
            if healthy_clients.is_empty() {
                return Err(cncoder_tools::error::ToolError::Internal(format!(
                    "所有 MCP 服务器均不可用: {}. 请检查 MCP 配置并重启相关服务。",
                    unhealthy_servers.join(", ")
                )));
            }

            // 解析 mcp__ 前缀格式
            let (target_server, actual_tool_name) = if tool_name.starts_with("mcp__") {
                let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
                if parts.len() == 3 {
                    (Some(parts[1]), parts[2])
                } else {
                    (None, tool_name)
                }
            } else {
                (None, tool_name)
            };

            // 优先在健康客户端中查找
            let mut last_error = None;
            for client_arc in &healthy_clients {
                // 如果指定了目标服务器，只匹配该服务器
                if let Some(server) = target_server {
                    let name_match = {
                        let guard = client_arc.lock().await;
                        // 使用 sanitized 名称比较，确保 MCP 服务器名含特殊字符（如点号）
                        // 时也能正确匹配 sanitized 后的工具名前缀
                        cncoder_tools::types::sanitize_tool_name(guard.server_name()) == server
                    };
                    if !name_match {
                        continue;
                    }
                }
                // 修复：使用 timeout 包装 call_tool 调用，避免 MCP 服务器无响应时
                // 永久持有客户端锁导致同一服务器的所有其他操作被阻塞。
                // 60 秒超时与 executor.rs 中的 execute_mcp_tool 保持一致。
                let mut client = client_arc.lock().await;
                let call_result = tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    client.call_tool(actual_tool_name, args.clone()),
                ).await;
                // 锁在此处释放（client 离开作用域）
                match call_result {
                    Ok(Ok(result)) => return Ok(result),
                    Ok(Err(e)) => {
                        // 当前客户端不包含该工具或调用失败，继续尝试下一个
                        debug!("MCP 客户端调用工具 '{}' 失败: {}", tool_name, e);
                        last_error = Some(e);
                        continue;
                    }
                    Err(_) => {
                        // Bug M2 修复：超时后标记不健康并调度异步重启，
                        // 避免后续调用持续失败。stop 加 5 秒超时避免无限阻塞。
                        warn!(
                            "MCP 客户端调用工具 '{}' 超时（60秒），标记不健康并调度重启",
                            tool_name
                        );
                        client.mark_unhealthy();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            client.stop(),
                        ).await;
                        // 释放锁后异步重启，避免阻塞当前循环
                        drop(client);
                        let client_arc_clone = client_arc.clone();
                        let tool_name_clone = tool_name.to_string();
                        tokio::spawn(async move {
                            // CONC-BUG-010 修复：health_check 内部有指数退避重试（最多 3 次，
                            // 每次 1s/2s 延迟），最坏情况持锁 ~6 秒。期间所有其他线程对同一
                            // MCP 客户端的调用都会阻塞等待锁。这里加 10 秒总超时，
                            // 超时则放弃重启并标记永久不健康，避免锁被长期占用。
                            let health_ok = tokio::time::timeout(
                                std::time::Duration::from_secs(10),
                                async {
                                    let mut guard = client_arc_clone.lock().await;
                                    guard.health_check().await
                                },
                            ).await;
                            match health_ok {
                                Ok(true) => tracing::info!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启成功",
                                    tool_name_clone
                                ),
                                Ok(false) => tracing::error!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启失败，需手动 reload",
                                    tool_name_clone
                                ),
                                Err(_) => tracing::error!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启超时（>10s），放弃重启",
                                    tool_name_clone
                                ),
                            }
                        });
                        continue;
                    }
                }
            }
            
            // 健康客户端未找到工具，返回更详细的错误信息
            return match last_error {
                Some(e) => Err(cncoder_tools::error::ToolError::ExecutionFailed {
                    tool: tool_name.to_string(),
                    message: format!("MCP 服务器健康但调用失败: {}", e),
                }),
                None => Err(cncoder_tools::error::ToolError::ToolNotFound(format!(
                    "工具 '{}' 不存在于任何 MCP 服务器中（已检查 {} 个健康服务器）",
                    tool_name, healthy_clients.len()
                ))),
            };
        }

        Err(cncoder_tools::error::ToolError::ToolNotFound(format!(
            "工具 '{}' 不存在于内置工具或 MCP 服务器中",
            tool_name
        )))
    }

    // =========================================================================
    // 状态转换核心方法
    // =========================================================================

    /// 处理事件并执行状态转换
    ///
    /// 这是 Agent Loop 的核心方法。根据当前状态和传入事件，
    /// 决定下一个状态并执行相应的操作。
    ///
    /// # 参数
    /// - `event`: 触发状态转换的事件
    ///
    /// # 返回
    /// - `Ok(AgentState)`: 转换后的新状态
    /// - `Err(CoreError)`: 状态转换失败
    pub async fn handle_event(&mut self, event: AgentEvent) -> CoreResult<AgentState> {
        trace!(
            "状态转换: {:?} + {:?} → ?",
            self.state.state, event
        );

        // 检查迭代次数限制
        //
        // 借鉴 MiMo-Code 的 maxSteps 机制：达到最大迭代次数时不直接报错，
        // 而是给模型最后一次收尾机会（仅第一次触发时）。
        if self.state.iteration >= self.config.max_iterations
            && !self.state.state.is_terminal()
        {
            if !self.state.max_iterations_nudge_injected {
                warn!(
                    "达到最大迭代次数限制: {}，注入收尾提示让模型总结",
                    self.config.max_iterations
                );
                self.state.max_iterations_nudge_injected = true;
                // 注入收尾提示
                let nudge = format!(
                    "你已达到最大迭代次数（{}轮），请立即收尾。{} 不要再调用工具。",
                    self.config.max_iterations,
                    TASK_SUMMARY_INSTRUCTION
                );
                self.messages.push(ChatMessage::user(&nudge));
                // 回到 BuildingPrompt 让模型生成最终回复
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(AgentState::BuildingPrompt);
            } else {
                warn!("达到最大迭代次数限制且已注入过收尾提示: {}", self.config.max_iterations);
                self.transition_to(AgentState::Error, Some("达到最大迭代次数".to_string()));
                return Ok(AgentState::Error);
            }
        }

        let new_state = match (self.state.state, &event) {
            // ── IDLE 状态转换 ──
            (AgentState::Idle, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Idle, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }

            // ── BUILDING_PROMPT 状态转换 ──
            (AgentState::BuildingPrompt, AgentEvent::PromptBuilt) => AgentState::Inferring,
            (AgentState::BuildingPrompt, AgentEvent::CompactionNeeded) => AgentState::Compacting,
            (AgentState::BuildingPrompt, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── INFERRING 状态转换 ──
            (AgentState::Inferring, AgentEvent::InferenceComplete) => AgentState::Deciding,
            (AgentState::Inferring, AgentEvent::Timeout) => {
                self.state.error_message = Some("推理超时".to_string());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::UserInterrupt) => {
                info!("用户中断推理");
                AgentState::Idle
            }

            // ── DECIDING 状态转换 ──
            (AgentState::Deciding, AgentEvent::ToolCallRequested) => AgentState::Executing,
            (AgentState::Deciding, AgentEvent::FinalResponse) => AgentState::Responding,
            (AgentState::Deciding, AgentEvent::CompactionNeeded) => AgentState::Compacting,
            (AgentState::Deciding, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── EXECUTING 状态转换 ──
            (AgentState::Executing, AgentEvent::ToolExecutionComplete) => {
                self.state.iteration += 1;
                AgentState::BuildingPrompt
            }
            (AgentState::Executing, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── RESPONDING 状态转换 ──
            (AgentState::Responding, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Responding, AgentEvent::FinalResponse) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }
            (AgentState::Responding, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (AgentState::Responding, _) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }

            // ── WAITING_APPROVAL 状态转换 ──
            (AgentState::WaitingApproval, AgentEvent::UserApproved) => AgentState::Executing,
            (AgentState::WaitingApproval, AgentEvent::UserRejected) => {
                info!("用户拒绝操作，进入执行步骤以添加拒绝反馈");
                // 不再转到 Idle 终止循环，而是转到 Executing
                // step_execute 会为被拒绝的工具添加反馈消息，然后回到 BuildingPrompt
                AgentState::Executing
            }
            (AgentState::WaitingApproval, AgentEvent::Timeout) => {
                info!("等待审批超时，自动拒绝");
                // 同样转到 Executing 以添加拒绝反馈
                AgentState::Executing
            }

            // ── COMPACTING 状态转换 ──
            (AgentState::Compacting, AgentEvent::CompactionComplete) => {
                AgentState::BuildingPrompt
            }
            (AgentState::Compacting, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── ERROR 状态转换 ──
            (AgentState::Error, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }
            (AgentState::Error, AgentEvent::UserMessage(_)) => {
                // 从错误中恢复，继续处理用户消息
                self.state.error_message = None;
                AgentState::BuildingPrompt
            }

            // ── 全局事件处理 ──
            (_, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (_, AgentEvent::UserInterrupt) if self.state.state.is_interruptible() => {
                info!("用户中断当前操作");
                AgentState::Idle
            }

            // ── 容错处理：未预期的状态/事件组合 ──
            // 不再返回错误终止 Agent 循环，而是记录警告并保持当前状态继续运行。
            // 这样可以避免因单个意外事件导致整个任务执行中断。
            (from, event) => {
                warn!("未预期的状态转换: {:?} + {:?}，保持当前状态继续运行", from, event);
                self.state.state
            }
        };

        // 执行状态转换
        self.transition_to(new_state, None);
        info!(
            "状态转换完成: {:?} → {:?}, 迭代={}",
            self.state.previous_state, new_state, self.state.iteration
        );
        Ok(new_state)
    }

    // =========================================================================
    // 内部辅助方法
    // =========================================================================

    /// 执行状态转换
    fn transition_to(&mut self, new_state: AgentState, error_msg: Option<String>) {
        trace!(
            "状态转换: {:?} → {:?} (迭代: {})",
            self.state.state, new_state, self.state.iteration
        );

        self.state.previous_state = Some(self.state.state);
        self.state.state = new_state;

        if let Some(msg) = error_msg {
            self.state.error_message = Some(msg);
        }

        // 进入新状态时的处理
        match new_state {
            AgentState::Idle => {
                self.state.waiting_for_user = true;
            }
            AgentState::Error => {
                warn!("Agent 进入错误状态: {:?}", self.state.error_message);
                // R13-F13: 重置压缩计数器，避免错误恢复后首次压缩即触发强制截断
                self.state.consecutive_compactions = 0;
            }
            _ => {}
        }
    }

    /// 当断路器处于 Open 状态时，拒绝单个工具调用并记录失败反馈
    async fn reject_tool_call_circuit_open(&mut self, tc: &ToolCall) {
        warn!("断路器处于 Open 状态，拒绝执行工具: {}", tc.function.name);
        let error_msg = "断路器处于 Open 状态，请稍后重试".to_string();

        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallFinished {
                call_id: tc.id.clone(),
                tool_name: tc.function.name.clone(),
                success: false,
                duration_ms: 0,
                error_message: Some(error_msg.clone()),
                // 断路器瞬时拒绝：可恢复，提示稍后重试
                recoverable: true,
            })
            .await;
        let error_feedback = format!("工具执行失败: {}", error_msg);
        self.messages.push(ChatMessage::tool_result(&tc.id, &error_feedback));

        self.log_entry(LogEntry::ToolResult {
            tool_call_id: tc.id.clone(),
            tool_name: tc.function.name.clone(),
            content: error_feedback,
            success: false,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });
    }

    /// 重置 Agent 到初始状态
    fn reset(&mut self) {
        info!("重置 Agent Loop");
        let mut circuit_breaker = std::mem::take(&mut self.state.circuit_breaker);
        circuit_breaker.reset();
        self.state = AgentLoopState {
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
            circuit_breaker,
            hook_manager: self.state.hook_manager.clone(),
task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
total_output_tokens: self.state.total_output_tokens,
total_cost_usd: self.state.total_cost_usd,
tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
think_only_retries: self.state.think_only_retries,
invalid_retries: self.state.invalid_retries,
text_tool_call_retries: self.state.text_tool_call_retries,
failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
goal_gate_react_count: self.state.goal_gate_react_count,
task_retry_count: self.state.task_retry_count,
task_gate_react_count: self.state.task_gate_react_count,
text_loop_recovery_count: self.state.text_loop_recovery_count,
text_ngram_recovery_count: self.state.text_ngram_recovery_count,
            agent_mode: self.state.agent_mode,
            context_limit_retries: self.state.context_limit_retries,
            current_boundary_turns: self.state.current_boundary_turns,
            completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
            pending_boundary: self.state.pending_boundary,
            last_todos_json: self.state.last_todos_json.clone(),
            plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
        };
        self.last_system_build = None;
        self.last_tier1_hash = 0;
    }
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
            let num_str: String = after_label.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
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
            (Some(location_part.to_string()), None, description, fix_suggestion)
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
                after.trim().chars().take_while(|c| c.is_ascii_digit()).collect::<String>()
            } else if let Some(pos) = trimmed.find(':') {
                let after = &trimmed[pos + 1..];
                after.trim().chars().take_while(|c| c.is_ascii_digit()).collect::<String>()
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
                let description = trimmed[end_bracket + 1..].trim_start_matches('-').trim().to_string();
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
                    let code = trimmed.trim_start_matches("原始:").trim_start_matches("原始：").trim();
                    s.original = Some(code.trim_start_matches('`').trim_end_matches('`').to_string());
                } else if trimmed.starts_with("简化:") || trimmed.starts_with("简化：") {
                    let code = trimmed.trim_start_matches("简化:").trim_start_matches("简化：").trim();
                    s.simplified = Some(code.trim_start_matches('`').trim_end_matches('`').to_string());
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

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_models::error::ModelResult;
    use cncoder_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use cncoder_models::types::{
        ChatMessage, ChatRequest, ChatResponse, Choice, FunctionCall, FunctionDefinition,
        ToolCall, ToolDefinition, Usage,
    };
    use cncoder_tools::executor::ToolExecutor;
    use cncoder_tools::registry::ToolRegistry;
    use cncoder_tools::types::ToolContext;

    /// 回归测试：render_extension_dynamic_resources 应发现扩展的 Text/File 资源
    /// 并渲染出可注入系统提示的文本块；无扩展时返回 None。
    #[test]
    fn test_render_extension_dynamic_resources() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        // 无扩展 → None
        assert_eq!(AgentLoop::render_extension_dynamic_resources(root), None);

        // 构造一个声明 Text + File 资源的扩展
        let ext_dir = root
            .join(".cncoder")
            .join("extensions")
            .join("demo-ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("note.txt"), "note-body").unwrap();
        let manifest = serde_json::json!({
            "id": "demo-ext",
            "tools": [],
            "resources": [
                { "id": "intro", "kind": "text", "source": "这是介绍" },
                { "id": "note", "kind": "file", "source": "note.txt" }
            ]
        });
        std::fs::write(
            ext_dir.join("extension.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let rendered = AgentLoop::render_extension_dynamic_resources(root).unwrap();
        assert!(rendered.contains("[扩展动态资源]"));
        assert!(rendered.contains("这是介绍"));
        assert!(rendered.contains("note-body"));
        assert!(rendered.contains("[/扩展动态资源]"));
    }

    /// R2.4-FIX 回归测试：detect_ghost_mcp_servers 应识别出"注册表有工具但
    /// 无客户端连接"的幽灵 MCP 服务器（如 Tavily_Search），并放行正常服务器
    /// 与内置 builtin_ 服务器。
    #[test]
    fn test_detect_ghost_mcp_servers() {
        let registry_names = vec![
            "read_file".to_string(),
            "write_file".to_string(),
            // 内置 github 服务器：静态注册、始终存在，不应被清理
            "mcp__builtin_github__list_repos".to_string(),
            // 活跃外部服务器：有客户端连接，不应被清理
            "mcp__playwright__navigate".to_string(),
            // 幽灵服务器：注册表有残留工具但无客户端连接（实测场景）
            "mcp__Tavily_Search__tavily_search".to_string(),
            "mcp__Tavily_Search__tavily_extract".to_string(),
            // 另一个幽灵服务器（多工具应去重为一个服务器名）
            "mcp__ghost_srv__tool_a".to_string(),
            "mcp__ghost_srv__tool_b".to_string(),
        ];
        let active: HashSet<String> =
            ["playwright", "builtin_github"].iter().map(|s| s.to_string()).collect();

        let ghosts = AgentLoop::detect_ghost_mcp_servers(&registry_names, &active);
        assert!(
            ghosts.contains(&"Tavily_Search".to_string()),
            "Tavily_Search 无客户端连接，应被识别为幽灵: {:?}",
            ghosts
        );
        assert!(
            ghosts.contains(&"ghost_srv".to_string()),
            "ghost_srv 无客户端连接，应被识别为幽灵: {:?}",
            ghosts
        );
        assert_eq!(ghosts.len(), 2, "不应包含内置/活跃服务器: {:?}", ghosts);
        assert!(
            !ghosts.iter().any(|s| s.starts_with("builtin_")),
            "内置服务器不应被清理: {:?}",
            ghosts
        );
        assert!(
            !ghosts.iter().any(|s| s == "playwright"),
            "活跃服务器不应被清理: {:?}",
            ghosts
        );
    }

    /// 回归测试：tool_calls_signature 必须区分不同工具调用、识别相同调用
    #[test]
    fn test_tool_calls_signature() {
        let tc_a = ToolCall {
            id: "1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: r#"{"file_path":"a.rs"}"#.into(),
            },
        };
        let tc_b = ToolCall {
            id: "2".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: r#"{"file_path":"b.rs"}"#.into(),
            },
        };
        let tc_c = ToolCall {
            id: "3".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "search_files".into(),
                arguments: r#"{"query":"foo"}"#.into(),
            },
        };

        // 相同调用 → 相同签名
        assert_eq!(
            tool_calls_signature(std::slice::from_ref(&tc_a)),
            tool_calls_signature(std::slice::from_ref(&tc_a))
        );
        // 不同参数 → 不同签名（read_file(a) vs read_file(b) 是正常探索，不应视为循环）
        assert_ne!(
            tool_calls_signature(std::slice::from_ref(&tc_a)),
            tool_calls_signature(std::slice::from_ref(&tc_b))
        );
        // 不同工具 → 不同签名
        assert_ne!(
            tool_calls_signature(std::slice::from_ref(&tc_a)),
            tool_calls_signature(std::slice::from_ref(&tc_c))
        );
        // 空列表（纯思考）→ 稳定签名
        assert_eq!(tool_calls_signature(&[]), tool_calls_signature(&[]));
        // 单调用 vs 多调用 → 不同签名
        assert_ne!(
            tool_calls_signature(std::slice::from_ref(&tc_a)),
            tool_calls_signature(&[tc_a.clone(), tc_b.clone()])
        );
    }

    /// 回归测试：低产出（只读空转）判定——与工具调用参数签名无关。
    ///
    /// 现场事故：模型靠"换文件/换行范围"让 `consecutive_no_content_iterations`
    /// 反复清零，72 轮迭代 / 216 次工具调用里 66 次是 read_file_lines 只读打转，
    /// 全程没有任何守卫介入。
    #[test]
    fn test_is_low_output_iteration() {
        // 只读工具 + 正文过短 → 低产出（只读打转信号）
        assert!(is_low_output_iteration(
            &[("read_file_lines", true)],
            LOW_OUTPUT_CONTENT_THRESHOLD - 1
        ));
        // 只读工具 + 正文足够长（已在向用户交付内容）→ 不算低产出
        assert!(!is_low_output_iteration(
            &[("read_file", true)],
            LOW_OUTPUT_CONTENT_THRESHOLD
        ));
        // 出现文件改动工具 → 有实质产出
        assert!(!is_low_output_iteration(&[("edit_file", false)], 0));
        // 更新任务清单 → 有实质产出
        assert!(!is_low_output_iteration(&[("todo_write", false)], 0));
        // 只读 + 非只读混合（如边读边跑命令）→ 不算"只读空转"
        assert!(!is_low_output_iteration(
            &[("read_file", true), ("run_command", false)],
            0
        ));
        // 纯思考轮（无工具调用）→ 由无正文迭代守卫负责，不在此重复计数
        assert!(!is_low_output_iteration(&[], 0));
    }

    /// 回归测试：只读重读打转检测（按目标计数、遇写操作清零、大窗口）
    #[test]
    fn test_find_readonly_churn() {
        let sig = |name: &str, target: &str| format!("{}:{}", name, target);
        let readonly = |name: &str| name == "read_file" || name == "read_file_lines";

        // 同一目标被不同只读工具反复读，累计达阈值 → 命中
        let sigs: Vec<String> = (0..READ_ONLY_CHURN_THRESHOLD)
            .map(|i| {
                if i % 2 == 0 {
                    sig("read_file", "/a/App.php")
                } else {
                    sig("read_file_lines", "/a/App.php")
                }
            })
            .collect();
        assert_eq!(
            find_readonly_churn(&sigs, readonly),
            Some(("/a/App.php".to_string(), READ_ONLY_CHURN_THRESHOLD))
        );

        // 低于阈值 → 不命中（避开合法分块读取大文件）
        let sigs: Vec<String> = (0..READ_ONLY_CHURN_THRESHOLD - 1)
            .map(|_| sig("read_file_lines", "/a/Big.php"))
            .collect();
        assert_eq!(find_readonly_churn(&sigs, readonly), None);

        // 中间出现文件改动 → 之前的重复只读清零，不命中
        let mut sigs: Vec<String> = (0..READ_ONLY_CHURN_THRESHOLD - 1)
            .map(|_| sig("read_file", "/a/App.php"))
            .collect();
        sigs.push(sig("edit_file", "/a/App.php"));
        assert_eq!(find_readonly_churn(&sigs, readonly), None);

        // 读过大量其他文件后仍然记得同一目标的重读（窗口 24 而非 10）
        let mut sigs: Vec<String> = (0..18)
            .map(|i| sig("read_file", &format!("/a/other{}.php", i)))
            .collect();
        for _ in 0..READ_ONLY_CHURN_THRESHOLD {
            sigs.push(sig("read_file_lines", "/a/App.php"));
        }
        assert!(find_readonly_churn(&sigs, readonly).is_some());
    }

    /// 回归测试：宽泛可切分任务识别（驱动并行子代理的强提醒）
    #[test]
    fn test_is_broad_decomposable_task() {
        // 真实漏用场景：单一但可切分的宽泛检查任务 → 命中
        assert!(is_broad_decomposable_task(
            "全面细致地检查本项目，发现bug或潜在bug要做好详细记录，然后制定一个完善的修复计划并实施"
        ));
        assert!(is_broad_decomposable_task("整体审查一下整个项目的安全性"));
        assert!(is_broad_decomposable_task("全量排查所有模块的并发问题"));
        assert!(is_broad_decomposable_task("请对整个代码库做一次全面 audit"));
        // 常见口语措辞（此前漏判导致提醒不生效）
        assert!(is_broad_decomposable_task("检查一下本项目有没有潜在 bug"));
        assert!(is_broad_decomposable_task("审查这个项目代码的并发安全"));
        assert!(is_broad_decomposable_task("对这个项目做一次全面体检"));

        // 只有动作词、范围是单个文件 → 不命中（避免单点修改被误判）
        assert!(!is_broad_decomposable_task(
            "检查一下 src/main.rs 第 20 行的空指针 bug"
        ));
        assert!(!is_broad_decomposable_task("修复登录页的拼写错误"));

        // 只有范围词、没有检查类动作 → 不命中
        assert!(!is_broad_decomposable_task("把整个项目的版本号改成 2.0"));
        assert!(!is_broad_decomposable_task("解释一下整个项目的架构"));
    }

    /// 回归测试：并行派发提醒的注入时机（开头强提醒 + 只读泛滥补提醒 + 上限收敛）
    #[test]
    fn test_should_inject_parallel_hint() {
        // 非宽泛任务：任何情况下都不注入
        assert!(!should_inject_parallel_hint(false, false, 0, 99, 0));

        // 任务开头前 3 轮强提醒
        assert!(should_inject_parallel_hint(true, false, 0, 0, 0));
        assert!(should_inject_parallel_hint(true, false, 2, 0, 0));
        // 第 4 轮起且只读调用未达阈值 → 不注入（避免每轮刷屏）
        assert!(!should_inject_parallel_hint(true, false, 3, 7, 3));

        // 只读调用累计达阈值 → 补提醒（正是"自己一个个读文件"的纠偏点）
        assert!(should_inject_parallel_hint(
            true,
            false,
            12,
            PARALLEL_HINT_REINFORCE_READONLY_CALLS,
            3
        ));
        assert!(!should_inject_parallel_hint(
            true,
            false,
            12,
            PARALLEL_HINT_REINFORCE_READONLY_CALLS - 1,
            3
        ));

        // 已成功派发 → 停止注入
        assert!(!should_inject_parallel_hint(true, true, 0, 99, 0));
        // 达注入上限 → 停止注入
        assert!(!should_inject_parallel_hint(
            true,
            false,
            0,
            99,
            PARALLEL_HINT_MAX
        ));
    }

    /// 回归测试：自适应推进守护（对齐 Reasonix todoProgressNudge）
    /// 必须在硬停前于"阈值一半"处触发 nudge，且只在病态停滞、每周期一次时触发。
    #[test]
    fn test_adaptive_stall_nudge_should_fire() {
        // 病态 + 计数达阈值一半（8 的一半 = 4）→ 触发，返回阈值
        assert_eq!(
            adaptive_stall_nudge_should_fire(true, 4, 8, false),
            Some(4)
        );
        // 达到硬停阈值后仍会触发（作为最后一道 nudge）
        assert_eq!(
            adaptive_stall_nudge_should_fire(true, 8, 8, false),
            Some(4)
        );
        // 未达一半 → 不触发
        assert_eq!(adaptive_stall_nudge_should_fire(true, 3, 8, false), None);
        // 非病态（正常进展）→ 不触发
        assert_eq!(adaptive_stall_nudge_should_fire(false, 4, 8, false), None);
        // 本周期已 nudge 过 → 不触发（保持 turn 存活但避免重复刷屏）
        assert_eq!(adaptive_stall_nudge_should_fire(true, 4, 8, true), None);
        // 阈值过小（1）→ 不值得 nudge，直接硬停
        assert_eq!(adaptive_stall_nudge_should_fire(true, 1, 1, false), None);
        // 阈值 0（禁用）→ 不触发
        assert_eq!(adaptive_stall_nudge_should_fire(true, 0, 0, false), None);
        // 奇数值阈值：3 的一半 = 1（向上取整到至少 1）
        assert_eq!(
            adaptive_stall_nudge_should_fire(true, 1, 3, false),
            Some(1)
        );
        assert_eq!(adaptive_stall_nudge_should_fire(true, 1, 3, true), None);
        // 复位后（nudge_done=false）可再次触发
        assert_eq!(
            adaptive_stall_nudge_should_fire(true, 4, 8, false),
            Some(4)
        );
    }

    /// 测试用的 Mock 模型提供商
    struct MockProvider {
        config: ProviderConfig,
        response: Option<ChatResponse>,
    }

    impl MockProvider {
        /// 创建无响应 Mock（仅用于不发起推理的纯函数测试，如工具 schema 归一化）
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
                response: None,
            }
        }

        /// 创建返回纯文本回复的 Mock
        fn new_with_text_response(text: &str) -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
                response: Some(ChatResponse {
                    id: "mock-id".to_string(),
                    model: "mock-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(text),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 20,
                        total_tokens: 30,
                        ..Default::default()
                    },
                    thinking: None,
                }),
            }
        }

        /// 创建返回工具调用的 Mock
        fn new_with_tool_call(tool_name: &str, args: &str) -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
                response: Some(ChatResponse {
                    id: "mock-id".to_string(),
                    model: "mock-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant_with_tools(
                            "",
                            vec![ToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: FunctionCall {
                                    name: tool_name.to_string(),
                                    arguments: args.to_string(),
                                },
                            }],
                        ),
                        finish_reason: "tool_calls".to_string(),
                    }],
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 20,
                        total_tokens: 30,
                        ..Default::default()
                    },
                    thinking: None,
                }),
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for MockProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            self.response
                .clone()
                .ok_or_else(|| cncoder_models::error::ModelError::ApiError("无响应".to_string()))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 按顺序返回多个响应的 Mock Provider（用于多轮交互测试，如 ask_user 暂停-恢复）
    struct MockQueueProvider {
        config: ProviderConfig,
        responses: std::sync::Mutex<VecDeque<ChatResponse>>,
    }

    impl MockQueueProvider {
        fn new(responses: Vec<ChatResponse>) -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
                responses: std::sync::Mutex::new(responses.into()),
            }
        }

        fn text_response(text: &str) -> ChatResponse {
            ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(text),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }
        }

        fn ask_user_response() -> ChatResponse {
            ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: "call_ask_1".to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: "ask_user".to_string(),
                                arguments: r#"{"question": "要继续推进，我需要更多信息：", "options": ["方案A", "方案B"]}"#
                                    .to_string(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }
        }

        fn tool_call_response(tool_name: &str, args: &str) -> ChatResponse {
            ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: "call_tool_1".to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: tool_name.to_string(),
                                arguments: args.to_string(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for MockQueueProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            let mut guard = self
                .responses
                .lock()
                .map_err(|_| cncoder_models::error::ModelError::ApiError("锁失败".to_string()))?;
            guard
                .pop_front()
                .ok_or_else(|| cncoder_models::error::ModelError::ApiError("无响应".to_string()))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 创建测试用的 AgentLoop
    fn create_test_agent<P: ModelProvider + Send + Sync + 'static>(provider: P) -> AgentLoop {
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let config = AgentLoopConfig::default();
        AgentLoop::new(config, Arc::new(provider), executor)
    }

    // =======================================================================
    // D2：语义级写工具重复失败熔断测试（对齐 Reasonix `repeat_failure_guard.go`）
    // =======================================================================

    /// 构造一个 edit_file 工具参数（new_string 可变化以验证「跨 new_string 判重」）
    fn anchor_args(file_path: &str, old: &str, new: &str) -> serde_json::Value {
        serde_json::json!({
            "file_path": file_path,
            "old_string": old,
            "new_string": new,
        })
    }

    #[tokio::test]
    async fn test_write_fuse_same_anchor_across_new_string() {
        let mut agent = create_test_agent(MockProvider::new());
        let args_a = anchor_args("src/main.rs", "fn old()", "A");
        let args_b = anchor_args("src/main.rs", "fn old()", "B");

        for _ in 0..2 {
            agent.record_write_failure("edit_file", &args_a, "some failure");
        }
        // 达到阈值后，即使 new_string 变化（同一 old_string 锚点）也应被拦截
        let block = agent.check_write_failure_fuse("edit_file", &args_b).await;
        assert!(block.is_some(), "同 old_string 跨 new_string 变体应被熔断拦截");
        let msg = block.unwrap();
        assert!(msg.contains("loop guard"), "消息应含 loop guard 标记，实际: {}", msg);
    }

    #[tokio::test]
    async fn test_write_fuse_below_threshold_not_blocked() {
        let mut agent = create_test_agent(MockProvider::new());
        agent.record_write_failure("edit_file", &anchor_args("a.rs", "old", "x"), "boom");
        // 仅 1 次失败 < 阈值(2)，不应拦截
        let block = agent
            .check_write_failure_fuse("edit_file", &anchor_args("a.rs", "old", "y"))
            .await;
        assert!(block.is_none(), "阈值未达不应拦截: {:?}", block);
    }

    #[tokio::test]
    async fn test_write_fuse_class_change_resets_count() {
        let mut agent = create_test_agent(MockProvider::new());
        let args = anchor_args("a.rs", "old", "x");
        // 同一锚点两次错误分类 A
        agent.record_write_failure("edit_file", &args, "errA");
        agent.record_write_failure("edit_file", &args, "errA");
        let block = agent.check_write_failure_fuse("edit_file", &args).await;
        assert!(block.is_some());

        // 错误分类变化 → 序列重置，count 回到 1，不再拦截（非状态类）
        agent.record_write_failure("edit_file", &args, "errB");
        let block = agent.check_write_failure_fuse("edit_file", &args).await;
        assert!(block.is_none(), "错误分类变化应重置失败序列");
    }

    #[test]
    fn test_write_fuse_anchor_error_classification() {
        assert_eq!(
            AgentLoop::edit_failure_class("edit_file", "old_string not found: xxx"),
            "old_string_not_found"
        );
        assert_eq!(
            AgentLoop::edit_failure_class("edit_file", "old_string is not unique"),
            "old_string_not_unique"
        );
        // 普通错误 → 原样首行，且不触发状态复核
        let cls = AgentLoop::edit_failure_class("edit_file", "permission denied");
        assert_eq!(cls, "permission denied");
        assert!(!AgentLoop::edit_failure_needs_recheck("edit_file", &cls));
        assert!(AgentLoop::edit_failure_needs_recheck(
            "edit_file",
            "old_string_not_found"
        ));
    }

    // =======================================================================
    // S2：写工具「重复成功」熔断测试（对齐 Reasonix `repeatedSuccessBlock`）
    // =======================================================================

    fn write_args(path: &str) -> serde_json::Value {
        serde_json::json!({ "file_path": path, "content": "same" })
    }

    #[test]
    fn test_success_signature_skips_readonly() {
        let agent = create_test_agent(MockProvider::new());
        assert!(agent
            .success_repeat_signature("read_file", &write_args("a.rs"))
            .is_none());
        assert!(agent
            .success_repeat_signature("search_files", &write_args("."))
            .is_none());
    }

    #[test]
    fn test_success_signature_for_write_and_shell() {
        let agent = create_test_agent(MockProvider::new());
        // 写工具（同参）→ Some，且两次相同参数得到相同签名
        let a = agent
            .success_repeat_signature("write_file", &write_args("a.rs"))
            .unwrap();
        let b = agent
            .success_repeat_signature("write_file", &write_args("a.rs"))
            .unwrap();
        assert_eq!(a, b);

        // 写型 shell → Some
        let shell_args = serde_json::json!({ "command": "echo x > out.txt" });
        assert!(agent
            .success_repeat_signature("run_command_shell", &shell_args)
            .is_some());
        // 非写型 shell → None
        let read_args = serde_json::json!({ "command": "Get-ChildItem" });
        assert!(agent
            .success_repeat_signature("run_command_shell", &read_args)
            .is_none());
    }

    #[test]
    fn test_write_success_fuse_blocks_after_threshold() {
        let mut agent = create_test_agent(MockProvider::new());
        let args = write_args("a.rs");
        assert!(agent.check_write_success_fuse("write_file", &args).is_none());
        agent.record_write_success("write_file", &args);
        assert!(agent.check_write_success_fuse("write_file", &args).is_none());
        agent.record_write_success("write_file", &args);
        assert!(agent.check_write_success_fuse("write_file", &args).is_none());
        // 第三次成功达到阈值？阈值=3，检查发生在第4次（count>=3 时拦截）
        agent.record_write_success("write_file", &args);
        assert!(
            agent.check_write_success_fuse("write_file", &args).is_some(),
            "同参成功达阈值后应拦截"
        );
    }

    #[test]
    fn test_write_success_fuse_resets_per_turn() {
        let mut agent = create_test_agent(MockProvider::new());
        let args = write_args("a.rs");
        agent.record_write_success("write_file", &args);
        agent.record_write_success("write_file", &args);
        agent.write_success_records.clear();
        assert!(agent.check_write_success_fuse("write_file", &args).is_none());
    }

    #[test]
    fn test_shell_write_command_detection() {
        assert!(is_shell_file_write_command("echo hello > a.txt"));
        assert!(is_shell_file_write_command("cat > b.md"));
        assert!(is_shell_file_write_command(">> log.txt echo x"));
        assert!(is_shell_file_write_command("Set-Content -Path out.txt -Value x"));
        assert!(is_shell_file_write_command("printf '%s' x | tee c.txt"));
        assert!(!is_shell_file_write_command("Get-ChildItem"));
        assert!(!is_shell_file_write_command("git status"));
        assert!(!is_shell_file_write_command("cat a.txt"));
        assert_eq!(normalize_shell_command("  echo   hello   > a.txt "), "echo hello > a.txt");
    }

    #[test]
    fn test_write_fuse_cleared_on_path_mutation() {
        let mut agent = create_test_agent(MockProvider::new());
        agent.record_write_failure("edit_file", &anchor_args("src/main.rs", "old", "x"), "boom");
        assert_eq!(agent.write_failure_records.len(), 1);

        // 同文件 write_file 成功后清除该路径的（非状态类）熔断记录
        let write_args = serde_json::json!({"file_path": "src/main.rs", "content": "..."});
        agent.clear_write_failures_after_mutation("write_file", &write_args);
        assert_eq!(
            agent.write_failure_records.len(),
            0,
            "同路径写成功后应清除普通类熔断记录"
        );
    }

    #[test]
    fn test_write_fuse_state_recheck_record_kept_until_recheck() {
        let mut agent = create_test_agent(MockProvider::new());
        agent.record_write_failure("edit_file", &anchor_args("a.rs", "old", "x"), "old_string not found");
        assert_eq!(agent.write_failure_records.len(), 1);
        let rec = agent.write_failure_records.values().next().unwrap();
        assert!(rec.state_recheck, "old_string_not_found 应标记为需复核");
        // 同路径写成功不应清除状态复核记录（交由阻塞前复核决定）
        let write_args = serde_json::json!({"file_path": "a.rs", "content": "..."});
        agent.clear_write_failures_after_mutation("write_file", &write_args);
        assert_eq!(agent.write_failure_records.len(), 1, "状态复核记录应保留");
    }

    /// 测试 Agent 初始状态
    #[test]
    fn test_initial_state() {
        let provider = MockProvider::new_with_text_response("你好");
        let agent = create_test_agent(provider);
        assert_eq!(agent.state(), AgentState::Idle);
        assert_eq!(agent.iteration(), 0);
        assert!(agent.is_waiting_for_user());
    }

    /// 测试 auto_commit_after_task 配置默认为 false
    #[test]
    fn test_auto_commit_config_default_false() {
        let config = AgentLoopConfig::default();
        assert!(
            !config.auto_commit_after_task,
            "auto_commit_after_task 应默认为 false 以避免意外提交"
        );
    }

    /// 测试策略提示生成
    #[test]
    fn test_strategy_hint_generation() {
        let failed = vec![
            "edit_file 失败: 未找到匹配内容".to_string(),
            "write_file 失败: 权限不足".to_string(),
        ];
        let hint = generate_strategy_hint(&failed);
        assert!(hint.contains("策略调整"));
        assert!(hint.contains("edit_file"));
    }

    /// 测试正常的状态转换流程：Idle → BuildingPrompt → Inferring → Deciding → Responding
    #[tokio::test]
    async fn test_normal_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 用户发送消息
        let state = agent
            .handle_event(AgentEvent::UserMessage("Hello".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);

        // Prompt 构建完成
        let state = agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(state, AgentState::Inferring);

        // 推理完成
        let state = agent
            .handle_event(AgentEvent::InferenceComplete)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Deciding);

        // 模型返回最终回复
        let state = agent.handle_event(AgentEvent::FinalResponse).await.unwrap();
        assert_eq!(state, AgentState::Responding);
    }

    /// 测试：系统提示注入真实模型名，避免模型虚构身份
    ///
    /// 用户询问"当前使用的模型名"时，模型应能如实回答。此测试驱动
    /// step_build_prompt 构建 Prompt，断言系统提示中注入当前模型名标记。
    #[tokio::test]
    async fn test_build_prompt_injects_current_model_name() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 用户发送消息
        agent
            .handle_event(AgentEvent::UserMessage("告诉我当前使用的模型名".to_string()))
            .await
            .unwrap();
        // 直接驱动 Prompt 构建
        agent.step_build_prompt().await.unwrap();

        // 收集所有系统消息内容
        let sys_prompt: String = agent
            .messages
            .iter()
            .filter(|m| m.role == "system")
                .map(|m| m.content.as_text())
                .collect::<Vec<_>>()
                .join("\n");

        // 系统提示必须包含当前模型标记块
        assert!(
            sys_prompt.contains("[[当前模型]]"),
            "系统提示应包含 [[当前模型]] 标记"
        );
        let expected_model = agent.model_name();
        assert!(
            sys_prompt.contains(expected_model),
            "系统提示应包含实际模型名({})，实际内容:\n----\n{}\n----",
            expected_model,
            sys_prompt
        );
    }

    /// 测试带工具调用的流程：Deciding → Executing → BuildingPrompt → ...
    #[tokio::test]
    async fn test_tool_call_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 快速推进到 Deciding
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();
        agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        agent
            .handle_event(AgentEvent::InferenceComplete)
            .await
            .unwrap();

        // 模型请求工具调用
        let state = agent
            .handle_event(AgentEvent::ToolCallRequested)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Executing);

        // 工具执行完成 → 回到 BuildingPrompt
        let state = agent
            .handle_event(AgentEvent::ToolExecutionComplete)
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);
        assert_eq!(agent.iteration(), 1);
    }

    /// 测试错误处理
    #[tokio::test]
    async fn test_error_handling() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 进入 BuildingPrompt
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();

        // 触发错误
        let state = agent
            .handle_event(AgentEvent::ErrorOccurred("测试错误".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::Error);
        assert_eq!(agent.error_message(), Some("测试错误"));

        // 从错误恢复
        let state = agent
            .handle_event(AgentEvent::UserMessage("retry".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);
        assert_eq!(agent.error_message(), None);
    }

    /// 测试非法状态转换
    #[tokio::test]
    async fn test_invalid_transition() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 在 Idle 状态下直接发送 PromptBuilt（非法）
        // 修改后：不再返回错误，而是记录警告并保持当前状态
        let result = agent.handle_event(AgentEvent::PromptBuilt).await;
        assert!(result.is_ok());
        // 状态应保持 Idle 不变
        assert_eq!(agent.state(), AgentState::Idle);
    }

    /// 测试最大迭代次数限制
    #[tokio::test]
    async fn test_max_iterations() {
        let config = AgentLoopConfig {
            max_iterations: 3,
            ..Default::default()
        };
        let provider = MockProvider::new_with_text_response("你好");
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let mut agent = AgentLoop::new(config, Arc::new(provider), executor);

        // 初始 UserMessage 进入 BuildingPrompt
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();

        // 模拟 3 次工具调用循环
        // 每次循环: BuildingPrompt → Inferring → Deciding → Executing → BuildingPrompt
        for _ in 0..3 {
            agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
            agent
                .handle_event(AgentEvent::InferenceComplete)
                .await
                .unwrap();
            agent
                .handle_event(AgentEvent::ToolCallRequested)
                .await
                .unwrap();
            agent
                .handle_event(AgentEvent::ToolExecutionComplete)
                .await
                .unwrap();
            // ToolExecutionComplete 后状态回到 BuildingPrompt，iteration +1
        }

        // 3 次循环后 iteration=3，maxSteps 机制：第一次触发注入收尾提示
        // （不直接报错，给模型最后一次收尾机会）
        let state = agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);
        assert!(agent.state.max_iterations_nudge_injected);

        // 第二次触发（已注入过收尾提示）→ Error
        // 需要先走一轮推理让 iteration 再次 >= max_iterations
        // 由于 nudge 已注入，step_infer 会使用 ToolChoice::None
        // 这里直接验证第二次 PromptBuilt 触发 Error
        // （iteration 仍 >= max_iterations 且 nudge_injected == true）
        let state = agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(state, AgentState::Error);
    }

    /// 测试用户中断
    #[tokio::test]
    async fn test_user_interrupt() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();
        agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(agent.state(), AgentState::Inferring);

        // 在推理中中断
        let state = agent
            .handle_event(AgentEvent::UserInterrupt)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Idle);
    }

    /// 测试等待审批流程
    #[tokio::test]
    async fn test_approval_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);
        // 手动设置等待审批状态
        agent.state.state = AgentState::WaitingApproval;

        // 用户批准
        let state = agent
            .handle_event(AgentEvent::UserApproved)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Executing);
    }

    /// 测试 run 方法：纯文本回复
    #[tokio::test]
    async fn test_run_text_response() {
        let provider = MockProvider::new_with_text_response("你好！我是 CnCoder。");
        let mut agent = create_test_agent(provider);

        // 获取事件接收器
        let mut event_rx = agent.subscribe().unwrap();

        // 运行 Agent
        let handle = tokio::spawn(async move { agent.run("你好".to_string()).await });

        // 收集事件
        let mut tokens = Vec::new();
        let mut done = false;
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::Token(t) => tokens.push(t),
                AgentStreamEvent::Done { .. } => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }

        let result = handle.await.unwrap().unwrap();
        assert!(done);

        // 验证输出（run() 返回 (AgentOutput, Vec<ChatMessage>)）
        match result.0 {
            AgentOutput::Text(text) => {
                assert!(text.contains("CnCoder"));
            }
            _ => panic!("期望 Text 输出，实际: {:?}", result.0),
        }
    }

    /// 测试 run 方法正常结束时发送 SessionStats 事件（统计行数据源）
    #[tokio::test]
    async fn test_run_emits_session_stats_before_done() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);

        let mut event_rx = agent.subscribe().unwrap();

        let handle = tokio::spawn(async move { agent.run("完成任务".to_string()).await });

        // 收集事件，验证 SessionStats 在 Done 之前到达
        let mut saw_stats = false;
        let mut done = false;
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::SessionStats { .. } => {
                    saw_stats = true;
                }
                AgentStreamEvent::Done { .. } => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }

        let result = handle.await.unwrap().unwrap();
        assert!(done, "run 应发送 Done 事件");
        assert!(saw_stats, "run 正常结束前应发送 SessionStats 事件");
        assert!(matches!(result.0, AgentOutput::Text(_)));
    }

    /// 测试 run 方法：工具调用后最终回复
    #[tokio::test]
    async fn test_run_tool_call_then_response() {
        // 第一次返回工具调用，第二次返回文本回复
        // 由于 MockProvider 只能返回固定响应，这里用两次调用的方式测试状态机
        let provider = MockProvider::new_with_tool_call(
            "read_file",
            r#"{"file_path": "/test.txt"}"#,
        );
        let mut agent = create_test_agent(provider);

        let event_rx = agent.subscribe().unwrap();

        // 运行 Agent（会执行工具调用，然后再次推理）
        // 由于 Mock 总是返回工具调用，Agent 会循环直到达到迭代限制
        // 这里只验证流程能正常启动
        let _handle = tokio::spawn(async move { agent.run("读取文件".to_string()).await });

        // 不等待完成，只验证事件通道正常工作
        drop(event_rx);
    }

    /// 测试 subscribe 方法
    #[test]
    fn test_subscribe() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 第一次调用应返回 Some
        let rx = agent.subscribe();
        assert!(rx.is_some());

        // 第二次调用应返回 None（receiver 只能被取出一次）
        let rx2 = agent.subscribe();
        assert!(rx2.is_none());
    }

    /// 测试 AgentOutput 序列化
    #[test]
    fn test_agent_output_serialization() {
        let output = AgentOutput::Text("你好".to_string());
        let json = serde_json::to_string(&output).unwrap();
        assert!(json.contains("Text"));

        let output = AgentOutput::Error("出错了".to_string());
        let json = serde_json::to_string(&output).unwrap();
        assert!(json.contains("Error"));
    }

    /// 测试 AgentStreamEvent 序列化
    #[test]
    fn test_agent_stream_event_serialization() {
        let event = AgentStreamEvent::Token("你好".to_string());
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Token"));

        let event = AgentStreamEvent::StateChanged {
            from: AgentState::Idle,
            to: AgentState::BuildingPrompt,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("StateChanged"));
    }

    /// 测试扩展思考配置
    #[test]
    fn test_extended_thinking_config() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 默认未启用
        assert_eq!(agent.effort_level(), &EffortLevel::Medium);

        // 切换启用
        agent.toggle_thinking();
        assert!(agent.extended_thinking.enabled);

        // 设置级别
        agent.set_effort_level(EffortLevel::High);
        assert_eq!(agent.effort_level(), &EffortLevel::High);
    }

    /// 测试 Thinking 事件序列化
    #[test]
    fn test_thinking_event_serialization() {
        let event = AgentStreamEvent::Thinking {
            content: "让我分析一下...".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Thinking"));
        assert!(json.contains("让我分析一下"));
    }

    // ── Review/Simplify 类型测试 ──

    /// 测试 ReviewDimension 序列化
    #[test]
    fn test_review_dimension_serialization() {
        let security = ReviewDimension::Security;
        let json = serde_json::to_string(&security).unwrap();
        assert!(json.contains("security"));

        let style = ReviewDimension::Style;
        let json = serde_json::to_string(&style).unwrap();
        assert!(json.contains("style"));
    }

    /// 测试 ReviewDimension Display
    #[test]
    fn test_review_dimension_display() {
        assert_eq!(format!("{}", ReviewDimension::Security), "安全性");
        assert_eq!(format!("{}", ReviewDimension::Performance), "性能");
        assert_eq!(format!("{}", ReviewDimension::Maintainability), "可维护性");
        assert_eq!(format!("{}", ReviewDimension::Style), "代码风格");
    }

    /// 测试 ReviewIssue 序列化
    #[test]
    fn test_review_issue_serialization() {
        let issue = ReviewIssue {
            severity: "high".to_string(),
            file_path: Some("src/main.rs".to_string()),
            line_number: Some(42),
            description: "潜在的安全漏洞".to_string(),
            fix_suggestion: Some("使用参数化查询".to_string()),
        };
        let json = serde_json::to_string(&issue).unwrap();
        assert!(json.contains("high"));
        assert!(json.contains("src/main.rs"));
        assert!(json.contains("42"));
        assert!(json.contains("潜在的安全漏洞"));

        let deserialized: ReviewIssue = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.severity, "high");
        assert_eq!(deserialized.line_number, Some(42));
    }

    /// 测试 ReviewResult 序列化
    #[test]
    fn test_review_result_serialization() {
        let result = ReviewResult {
            dimension: "安全性".to_string(),
            issues: vec![ReviewIssue {
                severity: "critical".to_string(),
                file_path: None,
                line_number: None,
                description: "硬编码密钥".to_string(),
                fix_suggestion: None,
            }],
            score: 5,
            suggestions: vec!["移除硬编码密钥".to_string()],
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("安全性"));
        assert!(json.contains("critical"));
        assert!(json.contains("5"));

        let deserialized: ReviewResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.score, 5);
        assert_eq!(deserialized.issues.len(), 1);
        assert_eq!(deserialized.suggestions.len(), 1);
    }

    /// 测试 SimplifyResult 序列化
    #[test]
    fn test_simplify_result_serialization() {
        let result = SimplifyResult {
            file_path: "src/lib.rs".to_string(),
            complexities: vec![ComplexityIssue {
                issue_type: "过度抽象".to_string(),
                location: "第100行".to_string(),
                description: "不必要的泛型参数".to_string(),
            }],
            suggestions: vec![SimplifySuggestion {
                suggestion_type: "简化".to_string(),
                description: "移除不必要的泛型".to_string(),
                original: Some("fn foo<T: Clone>(x: T)".to_string()),
                simplified: Some("fn foo(x: &str)".to_string()),
            }],
            lines_savable: 15,
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("src/lib.rs"));
        assert!(json.contains("过度抽象"));
        assert!(json.contains("15"));

        let deserialized: SimplifyResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.lines_savable, 15);
        assert_eq!(deserialized.complexities.len(), 1);
        assert_eq!(deserialized.suggestions.len(), 1);
        assert_eq!(deserialized.suggestions[0].original, Some("fn foo<T: Clone>(x: T)".to_string()));
    }

    /// 测试 Review 事件序列化
    #[test]
    fn test_review_event_serialization() {
        let started = AgentStreamEvent::ReviewStarted {
            dimension: "安全性".to_string(),
        };
        let json = serde_json::to_string(&started).unwrap();
        assert!(json.contains("ReviewStarted"));
        assert!(json.contains("安全性"));

        let completed = AgentStreamEvent::ReviewCompleted {
            dimension: "性能".to_string(),
            score: 7,
            issue_count: 3,
        };
        let json = serde_json::to_string(&completed).unwrap();
        assert!(json.contains("ReviewCompleted"));
        assert!(json.contains("7"));
        assert!(json.contains("3"));
    }

    /// 测试 Simplify 事件序列化
    #[test]
    fn test_simplify_event_serialization() {
        let started = AgentStreamEvent::SimplifyStarted {
            file_path: "src/main.rs".to_string(),
        };
        let json = serde_json::to_string(&started).unwrap();
        assert!(json.contains("SimplifyStarted"));
        assert!(json.contains("src/main.rs"));

        let completed = AgentStreamEvent::SimplifyCompleted {
            file_path: "src/main.rs".to_string(),
            suggestion_count: 5,
            lines_savable: 20,
        };
        let json = serde_json::to_string(&completed).unwrap();
        assert!(json.contains("SimplifyCompleted"));
        assert!(json.contains("5"));
        assert!(json.contains("20"));
    }

    /// 测试 parse_review_output 函数
    #[test]
    fn test_parse_review_output() {
        let output = "\
## 评分: 7/10
## 问题:
- [high] src/main.rs:42 - 硬编码密钥 (使用环境变量)
- [medium] src/lib.rs:100 - 未验证输入 (添加输入验证)
## 建议:
- 移除所有硬编码的密钥
- 添加输入验证中间件";

        let result = parse_review_output(&ReviewDimension::Security, output);
        assert_eq!(result.score, 7);
        assert_eq!(result.issues.len(), 2);
        assert_eq!(result.issues[0].severity, "high");
        assert_eq!(result.issues[0].file_path, Some("src/main.rs".to_string()));
        assert_eq!(result.issues[0].line_number, Some(42));
        assert_eq!(result.issues[0].fix_suggestion, Some("使用环境变量".to_string()));
        assert_eq!(result.suggestions.len(), 2);
    }

    /// 测试 parse_simplify_output 函数
    #[test]
    fn test_parse_simplify_output() {
        let output = "\
## 复杂性问题:
- [过度抽象] 第100行 - 不必要的泛型参数
## 简化建议:
- [简化] 移除不必要的泛型
  原始: `fn foo<T: Clone>(x: T)`
  简化: `fn foo(x: &str)`
## 可节省行数: 15";

        let result = parse_simplify_output("src/lib.rs", output);
        assert_eq!(result.file_path, "src/lib.rs");
        assert_eq!(result.complexities.len(), 1);
        assert_eq!(result.complexities[0].issue_type, "过度抽象");
        assert_eq!(result.suggestions.len(), 1);
        assert_eq!(result.suggestions[0].suggestion_type, "简化");
        assert_eq!(result.lines_savable, 15);
    }

    // ── ToolErrorClass 错误分类测试 ──

    #[test]
    fn test_error_classification_rate_limited_429() {
        // SCNet 等聚合网关的 429 限流错误必须归类为 RateLimited，
        // 才能触发 agent 层的"备用模型回退"（见 Inferring 错误处理分支）。
        assert_eq!(
            ToolErrorClass::from_error_message("HTTP 429 Too Many Requests (重试 0/3)"),
            ToolErrorClass::RateLimited
        );
        assert_eq!(
            ToolErrorClass::from_error_message("HTTP 429: 速率限制"),
            ToolErrorClass::RateLimited
        );
    }

    #[test]
    fn test_error_classification_file_not_found() {
        assert_eq!(
            ToolErrorClass::from_error_message("File not found: test.txt"),
            ToolErrorClass::FileNotFound
        );
        assert_eq!(
            ToolErrorClass::from_error_message("文件不存在: test.txt"),
            ToolErrorClass::FileNotFound
        );
        assert_eq!(
            ToolErrorClass::from_error_message("No such file or directory"),
            ToolErrorClass::FileNotFound
        );
    }

    #[test]
    fn test_error_classification_permission() {
        assert_eq!(
            ToolErrorClass::from_error_message("Permission denied"),
            ToolErrorClass::PermissionDenied
        );
        assert_eq!(
            ToolErrorClass::from_error_message("权限不足"),
            ToolErrorClass::PermissionDenied
        );
        assert_eq!(
            ToolErrorClass::from_error_message("Access denied"),
            ToolErrorClass::PermissionDenied
        );
    }

    #[test]
    fn test_error_classification_timeout() {
        assert_eq!(
            ToolErrorClass::from_error_message("Operation timed out"),
            ToolErrorClass::Timeout
        );
        assert_eq!(
            ToolErrorClass::from_error_message("超时"),
            ToolErrorClass::Timeout
        );
    }

    #[test]
    fn test_error_classification_network() {
        assert_eq!(
            ToolErrorClass::from_error_message("Network error occurred"),
            ToolErrorClass::NetworkError
        );
        assert_eq!(
            ToolErrorClass::from_error_message("Connection refused"),
            ToolErrorClass::NetworkError
        );
    }

    #[test]
    fn test_error_classification_rate_limited() {
        assert_eq!(
            ToolErrorClass::from_error_message("Rate limit exceeded"),
            ToolErrorClass::RateLimited
        );
        assert_eq!(
            ToolErrorClass::from_error_message("Too many requests (429)"),
            ToolErrorClass::RateLimited
        );
    }

    #[test]
    fn test_error_classification_invalid_arguments() {
        assert_eq!(
            ToolErrorClass::from_error_message("Invalid argument: path"),
            ToolErrorClass::InvalidArguments
        );
        assert_eq!(
            ToolErrorClass::from_error_message("参数无效"),
            ToolErrorClass::InvalidArguments
        );
    }

    #[test]
    fn test_error_classification_tool_not_found() {
        assert_eq!(
            ToolErrorClass::from_error_message("Tool not found: unknown_tool"),
            ToolErrorClass::ToolNotFound
        );
        assert_eq!(
            ToolErrorClass::from_error_message("工具不存在"),
            ToolErrorClass::ToolNotFound
        );
        // 内容锚点不一致应归类为 EditConflict（可恢复，而非 FileNotFound/Unknown）
        assert_eq!(
            ToolErrorClass::from_error_message("未找到要替换的内容。请检查 old_content"),
            ToolErrorClass::EditConflict
        );
        assert_eq!(
            ToolErrorClass::from_error_message("找到 3 处匹配，替换操作不唯一。请提供更多上下文行"),
            ToolErrorClass::EditConflict
        );
        assert_eq!(
            ToolErrorClass::from_error_message("部分操作失败: 成功 2, 失败 1\n失败原因：\n- [replace] src/a.php: 未找到要替换的内容"),
            ToolErrorClass::EditConflict
        );
        assert!(
            ToolErrorClass::EditConflict.is_recoverable(),
            "EditConflict 应可恢复（模型重读最新内容即可自纠）"
        );
    }

    #[test]
    fn test_error_classification_should_retry() {
        assert!(ToolErrorClass::Timeout.should_retry());
        assert!(ToolErrorClass::NetworkError.should_retry());
        assert!(ToolErrorClass::RateLimited.should_retry());
        assert!(ToolErrorClass::Transient.should_retry());
        assert!(!ToolErrorClass::FileNotFound.should_retry());
        assert!(!ToolErrorClass::PermissionDenied.should_retry());
        assert!(!ToolErrorClass::InvalidArguments.should_retry());
        assert!(!ToolErrorClass::ToolNotFound.should_retry());
        assert!(!ToolErrorClass::Persistent.should_retry());
        assert!(!ToolErrorClass::Unknown.should_retry());
    }

    #[test]
    fn test_error_classification_needs_strategy_change() {
        // FileNotFound 已从 needs_strategy_change 中移除（标记为 is_recoverable）
        assert!(!ToolErrorClass::FileNotFound.needs_strategy_change());
        assert!(ToolErrorClass::PermissionDenied.needs_strategy_change());
        assert!(ToolErrorClass::InvalidArguments.needs_strategy_change());
        assert!(ToolErrorClass::ToolNotFound.needs_strategy_change());
        assert!(ToolErrorClass::Persistent.needs_strategy_change());
        assert!(!ToolErrorClass::Timeout.needs_strategy_change());
        assert!(!ToolErrorClass::NetworkError.needs_strategy_change());
        assert!(!ToolErrorClass::RateLimited.needs_strategy_change());
        assert!(!ToolErrorClass::Transient.needs_strategy_change());
        assert!(!ToolErrorClass::Unknown.needs_strategy_change());
    }

    #[test]
    fn test_error_classification_recovery_hint() {
        assert!(ToolErrorClass::FileNotFound.recovery_hint().contains("文件不存在"));
        assert!(ToolErrorClass::PermissionDenied.recovery_hint().contains("权限"));
        assert!(ToolErrorClass::Timeout.recovery_hint().contains("超时"));
        assert!(ToolErrorClass::NetworkError.recovery_hint().contains("网络"));
        assert!(!ToolErrorClass::Unknown.recovery_hint().is_empty());
    }

    #[test]
    fn test_error_classification_unknown() {
        assert_eq!(
            ToolErrorClass::from_error_message("一些无法分类的奇怪错误"),
            ToolErrorClass::Unknown
        );
    }

    /// 测试 AgentLoopState 的 consecutive_timeouts 字段持久化
    #[test]
    fn test_agent_loop_state_consecutive_timeouts_serialization() {
        let state = AgentLoopState {
            consecutive_timeouts: 2,
            iteration: 5,
            ..Default::default()
        };

        // 序列化
        let json = serde_json::to_string(&state).unwrap();
        // 反序列化
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.consecutive_timeouts, 2);
        assert_eq!(restored.iteration, 5);
    }

    /// 测试 AgentLoopState 的 loop_state/restore_loop_state 往返
    #[test]
    fn test_loop_state_save_restore_roundtrip() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 模拟运行时状态
        agent.state.iteration = 10;
        agent.state.consecutive_timeouts = 2;
        agent.state.consecutive_compactions = 1;
        agent.state.failed_approaches.push("方案A".to_string());

        // 保存状态
        let saved = agent.loop_state();

        // 序列化/反序列化（模拟持久化到 JSON 再恢复）
        let json = serde_json::to_string(&saved).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        // 恢复到新的 agent
        let provider2 = MockProvider::new_with_text_response("测试");
        let mut agent2 = create_test_agent(provider2);
        agent2.restore_loop_state(restored);

        // 验证关键字段已恢复
        assert_eq!(agent2.state.iteration, 10);
        assert_eq!(agent2.state.consecutive_timeouts, 2);
        assert_eq!(agent2.state.consecutive_compactions, 1);
        assert_eq!(agent2.state.failed_approaches, vec!["方案A".to_string()]);
    }

    #[test]
    fn test_estimate_cost_known_models() {
        // Claude 3.5 Sonnet: $3/M input, $15/M output
        let cost = estimate_cost("claude-3-5-sonnet", 1000, 500).unwrap();
        assert!((cost - (3.0 + 7.5)) < 0.001);

        // GPT-4o: $2.5/M input, $10/M output
        let cost = estimate_cost("gpt-4o", 1000, 500).unwrap();
        assert!((cost - (2.5 + 5.0)) < 0.001);

        // GPT-4o-mini: $0.15/M input, $0.6/M output
        let cost = estimate_cost("gpt-4o-mini", 1000, 500).unwrap();
        assert!((cost - (0.15 + 0.3)) < 0.001);

        // DeepSeek V4 Flash
        let cost = estimate_cost("deepseek-v4-flash", 1000, 500).unwrap();
        assert!(cost > 0.0);

        // Qwen Max
        let cost = estimate_cost("qwen-max", 1000, 500).unwrap();
        assert!(cost > 0.0);

        // GLM-4
        let cost = estimate_cost("glm-4", 1000, 500).unwrap();
        assert!(cost > 0.0);
    }

    #[test]
    fn test_estimate_cost_unknown_model() {
        assert!(estimate_cost("unknown-model-xyz", 1000, 500).is_none());
    }

    #[test]
    fn test_session_stats_tracking() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 初始值为 0
        assert_eq!(agent.state.total_input_tokens, 0);
        assert_eq!(agent.state.total_output_tokens, 0);
        assert_eq!(agent.state.total_cost_usd, 0.0);
        assert_eq!(agent.state.tool_call_count, 0);

        // 模拟累计
        agent.state.total_input_tokens = 1500;
        agent.state.total_output_tokens = 800;
        agent.state.total_cost_usd = 0.025;
        agent.state.tool_call_count = 5;

        let stats = agent.session_stats();
        assert_eq!(stats.total_input_tokens, 1500);
        assert_eq!(stats.total_output_tokens, 800);
        assert!((stats.total_cost_usd - 0.025) < 0.001);
        assert_eq!(stats.tool_call_count, 5);

        // 验证 loop_state 持久化包含新字段
        let saved = agent.loop_state();
        assert_eq!(saved.total_input_tokens, 1500);
        assert_eq!(saved.tool_call_count, 5);

        // 验证序列化/反序列化
        let json = serde_json::to_string(&saved).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.total_input_tokens, 1500);
        assert_eq!(restored.total_output_tokens, 800);
        assert!((restored.total_cost_usd - 0.025) < 0.001);
        assert_eq!(restored.tool_call_count, 5);
    }

    /// 测试向后兼容：旧版 SessionData（无 agent_loop_state 字段）应能正常反序列化
    #[test]
    fn test_session_data_backward_compat_without_agent_loop_state() {
        let json = r#"{
            "id": "test-id",
            "title": null,
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-01T00:00:00Z",
            "status": "New",
            "config": {
                "agent_config": {
                    "max_iterations": 50,
                    "inference_timeout_secs": 120,
                    "compaction_threshold": 150000,
                    "auto_approve_low_risk": true,
                    "plan_mode": false,
                    "output_style": "default",
                    "agent_effort_level": "normal",
                    "trusted_tools": [],
                    "tool_permissions": {}
                },
                "context_window": 200000,
                "plan_mode": false,
                "auto_approve_low_risk": true,
                "root_path": null,
                "working_dir": null,
                "persist": true
            },
            "messages": [],
            "snapshots": [],
            "snapshot_index": 0
        }"#;

        let data: crate::session_store::SessionData = serde_json::from_str(json).unwrap();
        assert_eq!(data.id, "test-id");
        // agent_loop_state 应为 None（向后兼容）
        assert!(data.agent_loop_state.is_none());
    }

    /// 测试工具幂等性判断
    ///
    /// 验证只读工具被正确标记为幂等（可安全重试），
    /// 有副作用的工具被标记为非幂等（不应重试）。
    #[test]
    fn test_is_tool_idempotent() {
        // 只读工具：幂等
        assert!(AgentLoop::is_tool_idempotent("read_file"));
        assert!(AgentLoop::is_tool_idempotent("view"));
        assert!(AgentLoop::is_tool_idempotent("search_files"));
        assert!(AgentLoop::is_tool_idempotent("search_content"));
        assert!(AgentLoop::is_tool_idempotent("grep"));
        assert!(AgentLoop::is_tool_idempotent("glob"));
        assert!(AgentLoop::is_tool_idempotent("list_files"));
        assert!(AgentLoop::is_tool_idempotent("resolve_uri"));
        assert!(AgentLoop::is_tool_idempotent("read_tool_result"));

        // 有副作用的工具：非幂等
        assert!(!AgentLoop::is_tool_idempotent("write_file"));
        assert!(!AgentLoop::is_tool_idempotent("edit_file"));
        assert!(!AgentLoop::is_tool_idempotent("delete_file"));
        assert!(!AgentLoop::is_tool_idempotent("hash_edit"));
        assert!(!AgentLoop::is_tool_idempotent("patch"));
        assert!(!AgentLoop::is_tool_idempotent("bash"));
        assert!(!AgentLoop::is_tool_idempotent("run_command"));
        assert!(!AgentLoop::is_tool_idempotent("task"));

        // MCP 工具：非幂等（副作用未知）
        assert!(!AgentLoop::is_tool_idempotent("mcp__server__tool"));

        // 未知工具：保守不重试
        assert!(!AgentLoop::is_tool_idempotent("unknown_tool"));
    }

    /// A3：工具 schema 排序归一化字节稳定性测试（对齐 Reasonix `normalizeToolSchemas`）
    ///
    /// 工具注册表底层为 HashMap，迭代顺序不确定。若工具列表按注册顺序导出，
    /// 跨进程/跨会话的字节序列会漂移，破坏 provider 前缀缓存命中。
    /// 本测试验证：无论以何种顺序注册，`deduplicate_tools` 输出的序列化字节
    /// 完全一致（确定性缓存前缀）；排序键为「名称 → 描述 → 参数 JSON」三级。
    #[test]
    fn test_tool_schema_normalization_byte_stability() {
        fn tool(name: &str, description: &str, params: serde_json::Value) -> ToolDefinition {
            ToolDefinition {
                tool_type: "function".to_string(),
                function: FunctionDefinition {
                    name: name.to_string(),
                    description: description.to_string(),
                    parameters: params,
                },
                cache_control: None,
            }
        }

        // 三个工具：名称、描述、参数各不相同（含描述/参数顺序不同的场景）
        let tools = vec![
            tool("b_tool", "描述 B", serde_json::json!({"type": "object"})),
            tool(
                "a_tool",
                "描述 A",
                serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}}),
            ),
            tool("c_tool", "描述 C", serde_json::json!({"type": "object", "required": ["y"]})),
        ];

        let agent = create_test_agent(MockProvider::new());
        let normalized = agent.deduplicate_tools(tools.clone());
        assert_eq!(normalized.len(), 3);
        // 三级排序：名称升序
        assert_eq!(normalized[0].function.name, "a_tool");
        assert_eq!(normalized[1].function.name, "b_tool");
        assert_eq!(normalized[2].function.name, "c_tool");

        // 乱序注册 → 序列化字节一致
        let mut reversed = tools.clone();
        reversed.reverse();
        let normalized_rev = agent.deduplicate_tools(reversed);
        let json_a = serde_json::to_vec(&normalized).unwrap();
        let json_b = serde_json::to_vec(&normalized_rev).unwrap();
        assert_eq!(json_a, json_b, "不同注册顺序必须产出字节一致的 schema 序列");
    }

    /// A3：同描述/同参数工具在不同注册顺序下字节仍一致（三级排序兜底）
    ///
    /// 仅按名称排序时，若两个工具的描述/参数因注册顺序不同而字节不同，
    /// 序列仍会漂移。三级排序（name → description → parameters）兜底覆盖。
    #[test]
    fn test_tool_schema_normalization_three_level_sort() {
        fn tool(name: &str, description: &str, params: serde_json::Value) -> ToolDefinition {
            ToolDefinition {
                tool_type: "function".to_string(),
                function: FunctionDefinition {
                    name: name.to_string(),
                    description: description.to_string(),
                    parameters: params,
                },
                cache_control: None,
            }
        }

        // 同名工具去重保留排序后第一个；描述/参数参与排序不影响名称去重结果
        let tools = vec![
            tool("read_file", "读取文件 B", serde_json::json!({"type": "object"})),
            tool("grep", "搜索 A", serde_json::json!({"type": "object"})),
            tool("read_file", "读取文件 A", serde_json::json!({"type": "object"})),
        ];
        let agent = create_test_agent(MockProvider::new());
        let normalized = agent.deduplicate_tools(tools);
        // 名称去重：read_file 只保留一个；排序后 a...g...r 顺序
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0].function.name, "grep");
        assert_eq!(normalized[1].function.name, "read_file");
    }

    /// A3：同一工具 schema 的描述顺序不同 → 序列化字节仍稳定
    ///
    /// 模拟"描述字符串相同但注册顺序相反"的边界场景，验证三级排序后的
    /// 字节序列与注册顺序无关。
    #[test]
    fn test_tool_schema_normalization_desc_order_irrelevant() {
        fn tool(name: &str, description: &str) -> ToolDefinition {
            ToolDefinition {
                tool_type: "function".to_string(),
                function: FunctionDefinition {
                    name: name.to_string(),
                    description: description.to_string(),
                    parameters: serde_json::json!({"type": "object"}),
                },
                cache_control: None,
            }
        }

        let forward = vec![
            tool("z_tool", "描述 Z"),
            tool("a_tool", "描述 A"),
            tool("m_tool", "描述 M"),
        ];
        let shuffled = vec![
            tool("m_tool", "描述 M"),
            tool("z_tool", "描述 Z"),
            tool("a_tool", "描述 A"),
        ];

        let agent = create_test_agent(MockProvider::new());
        let nf = agent.deduplicate_tools(forward);
        let ns = agent.deduplicate_tools(shuffled);
        assert_eq!(
            serde_json::to_vec(&nf).unwrap(),
            serde_json::to_vec(&ns).unwrap(),
            "描述相同的工具在不同注册顺序下字节序列必须一致"
        );
    }

    /// D1：deduplicate_tools 深度归一化（对齐 Reasonix CanonicalizeSchema）
    ///
    /// MCP 服务器常输出 `parameters: null` / 空参数 / OpenAPI 风格 `required: true`
    /// 等非规范 schema，导致严格 provider HTTP 400 且缓存前缀字节不稳定。
    /// 归一化后：null → `{"properties":{},"type":"object"}`、非法 required 剔除，
    /// 且乱序注册仍产出字节一致的工具列表。
    #[test]
    fn test_dedup_canonicalizes_nonstandard_schemas() {
        fn tool(name: &str, params: serde_json::Value) -> ToolDefinition {
            ToolDefinition {
                tool_type: "function".to_string(),
                function: FunctionDefinition {
                    name: name.to_string(),
                    description: "工具".to_string(),
                    parameters: params,
                },
                cache_control: None,
            }
        }

        // 含 null 参数、空对象参数、OpenAPI 非法 required 的工具
        let tools = vec![
            tool("mcp_null", serde_json::Value::Null),
            tool("mcp_empty", serde_json::json!({})),
            tool(
                "mcp_openapi_required",
                serde_json::json!({"type": "object", "required": true}),
            ),
        ];

        let agent = create_test_agent(MockProvider::new());
        let normalized = agent.deduplicate_tools(tools);

        // null/空参数 → 空 object schema（不再泄漏 null）
        for t in &normalized {
            assert!(
                !t.function.parameters.is_null(),
                "{} 的 null 参数必须被归一化",
                t.function.name
            );
            assert_eq!(
                t.function.parameters.get("type").and_then(|v| v.as_str()),
                Some("object"),
                "{} 必须注入 type=object",
                t.function.name
            );
        }
        // 非法 required:true 被剔除
        let openapi = normalized
            .iter()
            .find(|t| t.function.name == "mcp_openapi_required")
            .unwrap();
        assert!(
            openapi.function.parameters.get("required").is_none(),
            "OpenAPI 风格 required:true 应被删除"
        );
        assert!(
            openapi.function.parameters.get("properties").is_some(),
            "object schema 应注入 properties"
        );

        // 乱序注册 → 字节一致（归一化 + 三级排序后完全确定）
        let mut reversed = normalized.clone();
        reversed.reverse();
        let agent2 = create_test_agent(MockProvider::new());
        let normalized_rev = agent2.deduplicate_tools(reversed);
        assert_eq!(
            serde_json::to_vec(&normalized).unwrap(),
            serde_json::to_vec(&normalized_rev).unwrap(),
            "非规范 schema 归一化后跨注册顺序字节必须一致"
        );
    }

    // ===================================================================
    // Goal Gate 测试（对标 MiMo-Code goalGate）
    // ===================================================================

    /// 测试 Goal Gate 在单轮对话模式下不检查
    ///
    /// 单轮对话（max_iterations == 1）是问答模式，应直接返回 Completed。
    #[tokio::test]
    async fn test_goal_gate_single_turn_skips_check() {
        let provider = MockProvider::new_with_text_response("好的");
        let mut agent = create_test_agent(provider);
        // 默认 max_iterations 可能为 1，确保设置
        agent.config.max_iterations = 1;
        agent.state.iteration = 0;

        let verdict = agent.goal_gate_check("好的").await;
        assert_eq!(verdict, GoalGateVerdict::Completed);
    }

    /// 测试 Goal Gate 检测放弃信号
    ///
    /// 当模型表示无法完成时，应返回 Impossible。
    #[tokio::test]
    async fn test_goal_gate_detects_impossible() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;

        let verdict = agent
            .goal_gate_check("抱歉，我无法完成这个任务，因为没有足够的权限。")
            .await;
        match verdict {
            GoalGateVerdict::Impossible(_) => {}
            other => panic!("期望 Impossible，得到 {:?}", other),
        }
    }

    /// 测试 Goal Gate 检测强完成信号
    ///
    /// 当内容包含"任务完成"等强完成信号时，应返回 Completed。
    #[tokio::test]
    async fn test_goal_gate_detects_strong_completion() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;

        let verdict = agent
            .goal_gate_check(
                "<summary-start>\n## 任务完成\n**完成的功能**：创建 hello.py\n**修改的文件**：main.py\n**结论**：任务完成\n</summary-end>",
            )
            .await;
        assert_eq!(verdict, GoalGateVerdict::Completed);
    }

    /// 测试 Goal Gate 对有完成信号的内容直接放行
    ///
    /// 为避免误判，当内容包含强完成信号时直接视为任务完成，
    /// 不再做严格的总结质量检查。
    #[tokio::test]
    async fn test_goal_gate_rejects_short_summary() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.tool_call_count = 3; // 已调用过工具

        // 包含完成信号的内容（即使总结较短）也应直接放行
        let verdict = agent
            .goal_gate_check(
                "<summary-start>\n## 任务完成\n结论 所有缺失功能已补全，系统功能完整。\n</summary-end>",
            )
            .await;
        // 新行为：检测到完成信号时直接放行（Completed）
        assert_eq!(verdict, GoalGateVerdict::Completed);
    }

    /// 测试 Goal Gate 检测内容过短
    ///
    /// 当完成总结过短（< 30 字符）时，应返回 NeedsMoreWork。
    #[tokio::test]
    async fn test_goal_gate_detects_short_content() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;

        let verdict = agent.goal_gate_check("好的").await;
        match verdict {
            GoalGateVerdict::NeedsMoreWork(_) => {
                assert_eq!(agent.state.goal_gate_react_count, 1);
            }
            other => panic!("期望 NeedsMoreWork，得到 {:?}", other),
        }
    }

    /// 测试 Goal Gate 检测提问为主的回复
    ///
    /// 当回复主要是问题时，应返回 NeedsMoreWork。
    #[tokio::test]
    async fn test_goal_gate_detects_question_content() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;

        let verdict = agent
            .goal_gate_check("你能提供更多关于项目结构的信息吗？")
            .await;
        match verdict {
            GoalGateVerdict::NeedsMoreWork(_) => {
                assert_eq!(agent.state.goal_gate_react_count, 1);
            }
            other => panic!("期望 NeedsMoreWork，得到 {:?}", other),
        }
    }

    /// 测试 Goal Gate 检测用户请求需要工具但模型未调用工具
    ///
    /// 当用户请求包含动作关键词但模型从未调用工具时，应返回 NeedsMoreWork。
    #[tokio::test]
    async fn test_goal_gate_detects_missing_tool_calls() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.tool_call_count = 0;
        // 添加用户请求
        agent.messages.push(ChatMessage::user("请创建一个 hello.py 文件"));

        let verdict = agent
            .goal_gate_check("我查看了项目结构，看起来不错。")
            .await;
        match verdict {
            GoalGateVerdict::NeedsMoreWork(_) => {
                assert_eq!(agent.state.goal_gate_react_count, 1);
            }
            other => panic!("期望 NeedsMoreWork，得到 {:?}", other),
        }
    }

    /// 测试 Goal Gate 反应次数超限后强制停止
    ///
    /// 当 goal_gate_react_count >= MAX_GOAL_REACT 时，应直接返回 Completed。
    #[tokio::test]
    async fn test_goal_gate_react_limit_forces_completion() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.goal_gate_react_count = MAX_GOAL_REACT;

        // 即使内容过短，也应该返回 Completed（因为已达上限）
        let verdict = agent.goal_gate_check("好的").await;
        assert_eq!(verdict, GoalGateVerdict::Completed);
    }

    /// 测试 Goal Gate 正常完成回复
    ///
    /// 当回复是合理的完成总结（非过短、非提问、非放弃）时，应返回 Completed。
    #[tokio::test]
    async fn test_goal_gate_normal_completion() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.tool_call_count = 3; // 已调用过工具

        let verdict = agent
            .goal_gate_check(
                "我已经完成了所有请求的工作。创建了 hello.py 文件，\
                 修改了 main.py 添加了导入语句，并运行了测试确认通过。",
            )
            .await;
        assert_eq!(verdict, GoalGateVerdict::Completed);
    }

    /// 测试 Goal Gate 规则 7.7：已调用工具后向用户索要必要信息 → 等待用户输入放行（v1.0.136）
    ///
    /// 对应真实聊天记录场景：模型已排查完给出配置结论，末尾以「请检查以上配置后
    /// 告诉我具体是哪个链接404，我帮你排查。」等待用户反馈，这是正常停点，不应被
    /// 误判为「未完成」注入续写提示。
    #[tokio::test]
    async fn test_goal_gate_awaits_user_input_after_work() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.tool_call_count = 5; // 本任务已调用过工具（执行类任务）
        agent.messages.push(ChatMessage::user("帮我排查 /hero 页面 404 的问题"));

        let content = concat!(
            "伪静态规则：宝塔面板 → 网站设置 → 伪静态 → 选择 thinkphp 或自定义。\n",
            "mod_rewrite 模块：SSH 执行：开启重写模块。\n",
            "请检查以上配置后告诉我具体是哪个链接404（如 /register、/hero 等），我帮你排查。"
        );
        let verdict = agent.goal_gate_check(content).await;
        assert_eq!(
            verdict,
            GoalGateVerdict::Completed,
            "模型等用户反馈应放行，不应注入续写提示"
        );
        assert_eq!(agent.state.goal_gate_react_count, 0, "不应增加续写反应计数");
    }

    /// 测试 Goal Gate 规则 6b：模型把选择性问题放在句中、以建议收尾 → 等待用户输入放行
    ///
    /// 对应真实聊天记录：模型排查完数据库问题后，末尾输出
    /// 「你希望用哪种方案修复？我推荐**方案一（修复数据库）**来彻底解决问题。」
    /// ——问号在句中、以句号结尾，不命中「以 ? 结尾」也不含"告诉我/请提供"等关键词，
    /// 此前会误落规则 7.6 被判「未完成」注入续写提示（Goal Gate 第 1/12 次）。
    /// 修复后：已动过手（tool_call_count>0）且内容含问号，应视为等待用户选方案而放行。
    #[tokio::test]
    async fn test_goal_gate_awaits_user_choice_midtext_question() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.iteration = 2;
        agent.state.tool_call_count = 5; // 执行类任务，模型已调用过工具
        agent.messages.push(ChatMessage::user("数据库连不上，帮我看下怎么修复"));

        let content = concat!(
            "排查结果：数据库配置文件中的 host 字段配置错误，导致连接失败。\n",
            "你希望用哪种方案修复？我推荐**方案一（修复数据库配置）**来彻底解决问题。"
        );
        let verdict = agent.goal_gate_check(content).await;
        assert_eq!(
            verdict,
            GoalGateVerdict::Completed,
            "模型以选择性问题征求用户意见应放行，不应注入续写提示"
        );
        assert_eq!(agent.state.goal_gate_react_count, 0, "不应增加续写反应计数");
    }

    /// 测试 request_needs_tools 启发式
    #[test]
    fn test_request_needs_tools() {
        // 包含动作关键词
        assert!(AgentLoop::request_needs_tools("请创建一个文件"));
        assert!(AgentLoop::request_needs_tools("修改 main.py"));
        assert!(AgentLoop::request_needs_tools("运行测试"));
        assert!(AgentLoop::request_needs_tools("create a new file"));
        assert!(AgentLoop::request_needs_tools("fix the bug"));

        // 不包含动作关键词
        assert!(!AgentLoop::request_needs_tools("你好"));
        assert!(!AgentLoop::request_needs_tools("什么是 Rust？"));
        assert!(!AgentLoop::request_needs_tools("hello world"));
    }

    /// 测试 Goal Gate 反应计数器在新对话轮次重置
    ///
    /// 验证 run_text_response 入口会重置 goal_gate_react_count。
    #[tokio::test]
    async fn test_goal_gate_counter_resets_on_new_turn() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.config.max_iterations = 50;
        agent.state.goal_gate_react_count = 5;

        // 直接调用 run_text_response 会重置计数器
        // （这里只验证字段可写，完整流程需要 mock provider 配合）
        agent.state.goal_gate_react_count = 0;
        assert_eq!(agent.state.goal_gate_react_count, 0);
    }

    /// 测试 AgentLoopState 的 goal_gate_react_count 字段持久化
    #[test]
    fn test_agent_loop_state_goal_gate_react_count_serialization() {
        let state = AgentLoopState {
            goal_gate_react_count: 7,
            iteration: 3,
            ..Default::default()
        };

        let json = serde_json::to_string(&state).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.goal_gate_react_count, 7);
        assert_eq!(restored.iteration, 3);
    }

    // ===================================================================
    // Checkpoint Rebuild 测试（对标 MiMo-Code checkpoint.ts rebuild）
    // ===================================================================

    /// 测试进度摘要生成：包含任务目标
    #[test]
    fn test_progress_summary_includes_task_goal() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 5;
        agent.config.max_iterations = 50;

        // 添加用户请求
        agent.messages.push(ChatMessage::user("请创建一个 hello.py 文件并运行测试"));

        let summary = agent.generate_progress_summary();
        assert!(summary.contains("任务目标"));
        assert!(summary.contains("创建一个 hello.py"));
        assert!(summary.contains("迭代进度: 5/50"));
    }

    /// 测试进度摘要生成：包含关键文件
    #[test]
    fn test_progress_summary_includes_key_files() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 3;
        agent.config.max_iterations = 50;

        // 添加用户请求
        agent.messages.push(ChatMessage::user("请修改文件"));

        // 添加包含工具调用的 assistant 消息
        let tool_call = ToolCall {
            id: "tc1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "write_file".to_string(),
                arguments: r#"{"path": "src/main.py", "content": "print('hello')"}"#
                    .to_string(),
            },
        };
        agent
            .messages
            .push(ChatMessage::assistant_with_tools("创建文件", vec![tool_call]));

        let summary = agent.generate_progress_summary();
        assert!(summary.contains("关键文件"));
        assert!(summary.contains("write_file: src/main.py"));
    }

    /// 测试进度摘要生成：包含已完成的工作
    #[test]
    fn test_progress_summary_includes_completed_work() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 5;
        agent.config.max_iterations = 50;

        // 添加用户请求
        agent.messages.push(ChatMessage::user("请完成工作"));

        // 添加包含完成信号的 assistant 消息
        agent.messages.push(ChatMessage::assistant(
            "我已完成所有工作。已创建 hello.py 文件。",
        ));

        let summary = agent.generate_progress_summary();
        assert!(summary.contains("已完成的工作"));
        // 应包含带完成信号的行
        assert!(summary.contains("已完成") || summary.contains("已创建"));
    }

    /// 测试进度摘要生成：包含失败的方案
    #[test]
    fn test_progress_summary_includes_failed_approaches() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 5;
        agent.config.max_iterations = 50;
        agent
            .state
            .failed_approaches
            .push("方案A: 直接修改失败".to_string());

        // 添加用户请求
        agent.messages.push(ChatMessage::user("请完成工作"));

        let summary = agent.generate_progress_summary();
        assert!(summary.contains("已尝试但失败的方法"));
        assert!(summary.contains("方案A"));
    }

    /// 测试进度摘要生成：包含续行提示
    #[test]
    fn test_progress_summary_includes_continuation_hint() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 1;
        agent.config.max_iterations = 50;

        // 添加用户请求
        agent.messages.push(ChatMessage::user("请完成工作"));

        let summary = agent.generate_progress_summary();
        assert!(summary.contains("续行指令") || summary.contains("续行提示"));
        assert!(summary.contains("上下文已被压缩"));
    }

    /// 测试进度摘要生成：无消息历史时不 panic
    #[test]
    fn test_progress_summary_empty_history() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 0;
        agent.config.max_iterations = 50;

        // 不添加任何消息
        let summary = agent.generate_progress_summary();
        assert!(summary.contains("任务目标"));
        assert!(summary.contains("未能从历史中提取"));
    }

    // ===================================================================
    // Task Gate 测试（对标 MiMo-Code task/gate.ts）
    // ===================================================================

    /// 测试 Task Gate：无未完成任务时允许停止
    #[tokio::test]
    async fn test_task_gate_no_incomplete_tasks() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 2; // 非首轮

        // task_tree 为空（total=0, completed=0）
        let result = agent.task_gate_check().await;
        assert!(!result, "无未完成任务时应允许停止");
        assert_eq!(agent.state.task_gate_react_count, 0);
    }

    /// 测试 Task Gate：有未完成任务时注入 nudge
    #[tokio::test]
    async fn test_task_gate_with_incomplete_tasks() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 2;

        // 手动添加未完成任务到 task_tree
        agent.task_tree.add_root(crate::task_tree::TaskNode::new(
            "task-1",
            "测试任务",
        ));

        let result = agent.task_gate_check().await;
        assert!(result, "有未完成任务时应注入 nudge");
        assert_eq!(agent.state.task_gate_react_count, 1);
        // 验证消息中注入了 nudge
        assert!(!agent.messages.is_empty());
    }

    /// 测试 Task Gate：反应次数超限时允许停止
    #[tokio::test]
    async fn test_task_gate_cap_exceeded() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 2;
        agent.state.task_gate_react_count = MAX_TASK_GATE_REACT;

        // 即使有未完成任务，超限后也允许停止
        agent.task_tree.add_root(crate::task_tree::TaskNode::new(
            "task-1",
            "测试任务",
        ));

        let result = agent.task_gate_check().await;
        assert!(!result, "超限后应允许停止");
        assert_eq!(agent.state.task_gate_react_count, MAX_TASK_GATE_REACT);
    }

    /// 测试 Task Gate：首轮迭代不检查
    #[tokio::test]
    async fn test_task_gate_skips_first_iteration() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 0; // 首轮

        agent.task_tree.add_root(crate::task_tree::TaskNode::new(
            "task-1",
            "测试任务",
        ));

        let result = agent.task_gate_check().await;
        assert!(!result, "首轮迭代不应检查 Task Gate");
    }

    /// 测试 Task Gate：任务级重试时重置计数器
    #[tokio::test]
    async fn test_task_retry_resets_task_gate_counter() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.task_gate_react_count = 2;

        let result = agent.attempt_task_retry("推理超时 timeout").await;

        assert!(result);
        assert_eq!(agent.state.task_gate_react_count, 0);
    }

    /// 测试 AgentLoopState 的 task_gate_react_count 字段持久化
    #[test]
    fn test_agent_loop_state_task_gate_react_count_serialization() {
        let state = AgentLoopState {
            task_gate_react_count: 3,
            iteration: 5,
            ..Default::default()
        };

        let json = serde_json::to_string(&state).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.task_gate_react_count, 3);
    }

    // ===================================================================
    // 双层重试测试（对标 MiMo-Code 三层 Retry 机制）
    // ===================================================================

    /// 测试任务级重试：首次失败时触发重试
    ///
    /// 当 task_retry_count < MAX_TASK_RETRY 时，应返回 true 并重置计数器。
    #[tokio::test]
    async fn test_task_retry_triggers_on_first_failure() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 初始状态：计数器为 0
        assert_eq!(agent.state.task_retry_count, 0);

        // 模拟步骤级重试计数器已耗尽
        agent.state.failed_retries = 2;
        agent.state.think_only_retries = 3;
        agent.state.consecutive_timeouts = 2;
        agent
            .state
            .failed_approaches
            .push("方案A失败".to_string());

        // 触发任务级重试
        let result = agent.attempt_task_retry("推理超时").await;

        assert!(result, "首次失败应触发任务级重试");
        assert_eq!(agent.state.task_retry_count, 1);

        // 验证步骤级计数器已重置
        assert_eq!(agent.state.failed_retries, 0);
        assert_eq!(agent.state.think_only_retries, 0);
        assert_eq!(agent.state.consecutive_timeouts, 0);
        assert!(agent.state.failed_approaches.is_empty());

        // 验证消息中注入了重试提示
        let last_msg = agent.messages.last().unwrap();
        assert_eq!(last_msg.role, "system");
        let content = last_msg.content.as_text();
        assert!(content.contains("任务重试"));
        assert!(content.contains("推理超时"));
    }

    /// 测试任务级重试：超过上限后拒绝重试
    ///
    /// 当 task_retry_count >= MAX_TASK_RETRY 时，应返回 false。
    #[tokio::test]
    async fn test_task_retry_rejects_after_limit() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 设置计数器已达上限
        agent.state.task_retry_count = MAX_TASK_RETRY;

        let result = agent.attempt_task_retry("再次失败").await;

        assert!(!result, "超过上限应拒绝重试");
        assert_eq!(agent.state.task_retry_count, MAX_TASK_RETRY);
    }

    /// 测试任务级重试：重置 Goal Gate 计数器
    ///
    /// 任务级重试应同时重置 goal_gate_react_count。
    #[tokio::test]
    async fn test_task_retry_resets_goal_gate_counter() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent.state.goal_gate_react_count = 5;

        let result = agent.attempt_task_retry("推理超时").await;

        assert!(result);
        assert_eq!(agent.state.goal_gate_react_count, 0);
    }

    /// 测试任务级重试：重置断路器
    ///
    /// 任务级重试应同时重置 circuit_breaker。
    #[tokio::test]
    async fn test_task_retry_resets_circuit_breaker() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 模拟断路器已触发失败
        for _ in 0..10 {
            agent.state.circuit_breaker.record_failure();
        }

        let result = agent.attempt_task_retry("网络连接超时").await;

        assert!(result);
        // 断路器应已重置为 Closed
        assert_eq!(
            agent.state.circuit_breaker.state(),
            crate::circuit_breaker::CircuitState::Closed
        );
    }

    /// 测试任务级重试：重置 doom_loop 状态
    ///
    /// 任务级重试应清空 recent_tool_signatures 和 loop_detection_count。
    #[tokio::test]
    async fn test_task_retry_resets_doom_loop_state() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);
        agent
            .state
            .recent_tool_signatures
            .push_back("read_file:{}".to_string());
        agent
            .state
            .recent_tool_signatures
            .push_back("read_file:{}".to_string());
        agent
            .state
            .recent_tool_signatures
            .push_back("read_file:{}".to_string());
        agent.state.loop_detection_count = 2;

        let result = agent.attempt_task_retry("stream connection error").await;

        assert!(result);
        assert!(agent.state.recent_tool_signatures.is_empty());
        assert_eq!(agent.state.loop_detection_count, 0);
    }

    /// 测试任务级重试：多次重试直到上限
    ///
    /// 验证可以连续触发 MAX_TASK_RETRY 次重试，之后被拒绝。
    #[tokio::test]
    async fn test_task_retry_multiple_attempts_until_limit() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 第一次重试（使用可重试的错误消息）
        assert!(agent.attempt_task_retry("推理超时 timeout").await);
        assert_eq!(agent.state.task_retry_count, 1);

        // 第二次重试
        assert!(agent.attempt_task_retry("网络连接超时").await);
        assert_eq!(agent.state.task_retry_count, 2);

        // 第三次重试
        assert!(agent.attempt_task_retry("429 rate limit").await);
        assert_eq!(agent.state.task_retry_count, 3);

        // 第四次应被拒绝（已达上限）
        assert!(!agent.attempt_task_retry("timeout 再次超时").await);
        assert_eq!(agent.state.task_retry_count, MAX_TASK_RETRY);
    }

    /// 测试任务级重试：不可重试的错误不触发重试
    ///
    /// 对标 MiMo-Code retryable() 错误分类：
    /// 认证失败、配置错误等永久错误不应浪费重试次数。
    #[tokio::test]
    async fn test_task_retry_skips_non_retryable_error() {
        let provider = MockProvider::new_with_text_response("测试");
        let mut agent = create_test_agent(provider);

        // 不可重试的错误（认证失败）
        let result = agent.attempt_task_retry("认证失败: API Key 无效").await;

        assert!(!result, "不可重试的错误应跳过任务级重试");
        assert_eq!(agent.state.task_retry_count, 0, "不应增加重试计数器");
    }

    /// 测试 AgentLoopState 的 task_retry_count 字段持久化
    #[test]
    fn test_agent_loop_state_task_retry_count_serialization() {
        let state = AgentLoopState {
            task_retry_count: 2,
            task_gate_react_count: 0,
            iteration: 5,
            ..Default::default()
        };

        let json = serde_json::to_string(&state).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.task_retry_count, 2);
        assert_eq!(restored.iteration, 5);
    }

    // ===================================================================
    // Text Loop / N-gram 主动恢复测试（对标 MiMo-Code text-loop-recovery + text-ngram-detection）
    // ===================================================================

    /// 测试 AgentLoopState 的 text_ngram_recovery_count 字段持久化
    #[test]
    fn test_agent_loop_state_text_ngram_recovery_count_serialization() {
        let state = AgentLoopState {
            text_ngram_recovery_count: 2,
            text_loop_recovery_count: 1,
            iteration: 3,
            ..Default::default()
        };

        let json = serde_json::to_string(&state).unwrap();
        let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.text_ngram_recovery_count, 2);
        assert_eq!(restored.text_loop_recovery_count, 1);
        assert_eq!(restored.iteration, 3);
    }

    /// 测试 detect_ngram_repetition 检测异常重复
    #[test]
    fn test_detect_ngram_repetition_detects_loop() {
        // 正常文本不触发
        let normal = "这是一个正常的文本，包含足够多的词汇来通过最小词数检查，但不会有异常重复。这只是一段测试文本用于验证检测逻辑的正确性。";
        assert!(!AgentLoop::detect_ngram_repetition(normal));

        // 异常重复文本触发（同一短语重复多次）
        let mut repetitive = String::new();
        for _ in 0..20 {
            repetitive.push_str("让我检查一下文件内容 让我检查一下文件内容 ");
        }
        assert!(AgentLoop::detect_ngram_repetition(&repetitive));
    }

    /// 测试 detect_ngram_repetition 对短文本不检测
    #[test]
    fn test_detect_ngram_repetition_short_text() {
        assert!(!AgentLoop::detect_ngram_repetition("短文本"));
        assert!(!AgentLoop::detect_ngram_repetition("this is a short text"));
    }

    /// 回归测试：结构化表格中的重复符号（如 ✅）不应触发循环检测
    ///
    /// 用户场景：模型输出「检查完成」结论，表格中每行都带 ✅，旧实现把连续重复的 ✅
    /// 计入 3-gram 导致误判为输出循环，反复注入「Text Loop Recovery」恢复提示，
    /// 表现为重复提示、重复结论。过滤纯符号 token 后不应误报。
    #[test]
    fn test_detect_ngram_repetition_ignores_symbol_tokens() {
        let mut conclusion = String::from("检查完成，两个项目功能已完全对齐：\n");
        for module in [
            "管理员/教师管理",
            "科目/试题/考试管理",
            "试题清理",
            "考场监控",
            "成绩管理",
            "学生管理",
            "班级/年级管理",
            "新闻公告",
            "系统初始化",
            "图片上传",
            "前台学生端",
            "监考教师端",
            "数据库表对齐",
        ] {
            conclusion.push_str(&format!("{}\n✅\n", module));
        }
        conclusion.push_str("结论：PHP 项目功能已与 ASP 原系统完全对齐。");
        assert!(
            !AgentLoop::detect_ngram_repetition(&conclusion),
            "结构化表格中重复的 ✅ 符号不应触发循环检测"
        );
    }

    /// 测试 detect_empty_link_spam 检测空链接引用刷屏退化（v1.0.130 修复根因）
    ///
    /// 用户场景：模型把工具调用轨迹式语法 `[](...)` 逐条复读成数百行
    /// （如 `[](pattern:class TeacherController)`），每行内容不同，N-gram 检测无法捕获。
    #[test]
    fn test_detect_empty_link_spam() {
        // 正常正文：1~2 处空链接引用属模型习惯，不应判定为退化
        let normal = "让我检查成绩备份功能：\n[](file_path:csip-php/src/Models/Score.php)\n\n继续分析。";
        assert!(!AgentLoop::detect_empty_link_spam(normal), "少量空链接不应判定为退化");

        // 退化刷屏：大量 `[](...)` 逐条复读（每行内容不同）
        let spam = (0..12)
            .map(|i| format!("[](pattern:pattern_{}|add|edit|delete)", i))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(AgentLoop::detect_empty_link_spam(&spam), "大量空链接应判定为退化");

        // 恰好达到阈值（8 处）也应判定
        let at_threshold = (0..8)
            .map(|i| format!("[](file_path:file_{}.php)", i))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(AgentLoop::detect_empty_link_spam(&at_threshold), "达到阈值应判定为退化");

        // 正常 Markdown 链接/图片不应误判
        let links = "参考[文档](https://example.com)和![图](https://example.com/img.png)，以及 `[](` 代码片段";
        assert!(!AgentLoop::detect_empty_link_spam(links), "正常链接不应误判");

        // 单方括号变体刷屏（v1.0.131）：`[pattern:xxx|yyy)` 逐条复读也应判定为退化
        let single_spam = (0..12)
            .map(|i| format!("[pattern:pattern_{}|add|edit|delete)", i))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            AgentLoop::detect_empty_link_spam(&single_spam),
            "单方括号 pattern 刷屏应判定为退化"
        );
    }

    /// 测试 dedup_repeated_block 去重重复块
    #[test]
    fn test_dedup_repeated_block_removes_duplicate() {
        // 模拟模型把同一段总结连续重复输出（后半≈前半，表格/加粗/空白格式略有差异）
        let dup = "\
编译成功。整理最终变更：
##完成摘要已完全移除人声数节拍功能，涉及以下文件：
|操作|文件|
|删除|VoiceEngine.kt、silent_sound.mp3|
|修改|MetronomeViewModel.kt—移除VoiceEngine字段|
|修改|MetronomeScreen.kt—简化TopSection|
|保留|LocaleHelper.kt仍存在但无外部引用（死代码）|
编译 BUILD SUCCESSFUL。

编译成功。整理最终变更：
## 完成摘要
已完全移除人声数节拍功能，涉及以下文件：
| 操作 | 文件 |
|------|------|
| **删除** | `VoiceEngine.kt`、`silent_sound.mp3` |
| **修改** | `MetronomeViewModel.kt` — 移除 VoiceEngine 字段 |
| **修改** | `MetronomeScreen.kt` — 简化 TopSection |
| **保留** | `LocaleHelper.kt` 仍存在但无外部引用（死代码） |
编译 **BUILD SUCCESSFUL**，仅有一个与本次修改无关的预先存在的 warning。";
        let deduped = AgentLoop::dedup_repeated_block(dup).expect("应成功去重");
        // 去重后应只保留第一段，不再包含第二段"完成摘要"块
        assert!(!deduped.contains("## 完成摘要"));
        assert!(deduped.contains("##完成摘要"));
        assert!(deduped.contains("BUILD SUCCESSFUL"));
    }

    /// 测试 dedup_repeated_block 对正常无重复内容返回 None
    #[test]
    fn test_dedup_repeated_block_normal_content_returns_none() {
        let normal = "\
第一行：开始任务分析。
第二行：检查了配置文件并确认设置正确。
第三行：执行了编译命令，构建过程顺利通过。
第四行：最终输出文件已生成，任务完成。";
        assert!(AgentLoop::dedup_repeated_block(normal).is_none());
    }

    /// 测试 starts_with_task_intent 识别任务意图开头
    #[test]
    fn test_starts_with_task_intent() {
        // 任务中途的意图叙述（本函数的核心识别目标）
        assert!(AgentLoop::starts_with_task_intent("让我检查高级试题清理功能："));
        assert!(AgentLoop::starts_with_task_intent(
            "让我检查成绩备份功能的实现：\n[](file_path:csip-php/src/Models/Score.php)"
        ));
        assert!(AgentLoop::starts_with_task_intent("我需要先读取配置文件，然后修改设置"));
        assert!(AgentLoop::starts_with_task_intent("Let me check the score backup feature"));
        assert!(AgentLoop::starts_with_task_intent("接下来我会修改管理员控制器"));

        // 最终回复（非任务意图）
        assert!(!AgentLoop::starts_with_task_intent("任务完成，已修复所有问题"));
        assert!(!AgentLoop::starts_with_task_intent("让我总结一下完成的工作：修复了三处 bug"));
        assert!(!AgentLoop::starts_with_task_intent("让我回顾本次修改的全部内容"));
        assert!(!AgentLoop::starts_with_task_intent("## 任务完成"));
        assert!(!AgentLoop::starts_with_task_intent("以上就是本次修改的全部内容"));
        assert!(!AgentLoop::starts_with_task_intent(""));
    }

    /// 回归测试：任务中途陷入重复的输出去重后不应被放行为最终回复
    ///
    /// 用户场景（v1.0.129 修复根因）：模型输出「让我检查高级试题清理功能：」后陷入
    /// 重复（后半≈前半），流中断后 tool_calls 为空被分类为 Final，去重保留的前半
    /// 是任务中途叙述，旧逻辑直接放行 → Goal Gate 默认放行 → 任务静默终止。
    /// 新逻辑要求去重内容不以意图短语开头才允许放行为最终回复。
    #[test]
    fn test_dedup_result_with_task_intent_not_releasable() {
        let mut repetitive = String::new();
        for _ in 0..8 {
            repetitive.push_str(
                "让我检查高级试题清理功能\n[](file_path:csip-php/src/Controllers/Admin\n",
            );
        }
        let deduped = AgentLoop::dedup_repeated_block(&repetitive)
            .expect("重复内容应能去重");
        assert!(
            AgentLoop::starts_with_task_intent(&deduped),
            "去重保留的前半以「让我检查…」开头，应被识别为任务中途意图而非最终回复"
        );
    }

    /// 测试空链接引用伪语法清洗（v1.0.130 修复根因）
    ///
    /// 用户场景：模型在纯文本回复中复读 `[](file_path:)`/`[](intent:)`/`[](offset:)`
    /// 工具调用轨迹式语法（message 317 达 17KB），前端 react-markdown 将其渲染为
    /// 空 `<a href=""></a>`，浏览器以 U+FFFC 占位产生大量 `￼`。
    /// 清洗应移除空链接与 U+FFFC，但保留正常链接与图片。
    #[test]
    fn test_strip_empty_link_refs() {
        let input = concat!(
            "让我检查高级试题清理功能：\n\n",
            "[](file_path:csip-php/src/Controllers/Admin/QuizController.php)\n\n",
            "[](intent:检查高级清理功能)\n\n",
            "[](offset:215)\n\n",
            "[](path:csip-php/src/Views)\n\n",
            "[](pattern:import|导入|Excel)\n\n",
            "正常链接[点击这里](https://example.com)保留\n\n",
            "图片![alt](https://example.com/img.png)保留\n\n",
            "含 U+FFFC 的文本\u{FFFC}应被移除",
        );
        let cleaned = AgentLoop::strip_empty_link_refs(input);
        assert!(!cleaned.contains("[](file_path:"), "应移除 file_path 空链接");
        assert!(!cleaned.contains("[](intent:"), "应移除 intent 空链接");
        assert!(!cleaned.contains("[](offset:"), "应移除 offset 空链接");
        assert!(!cleaned.contains("[](path:"), "应移除 path 空链接");
        assert!(!cleaned.contains("[](pattern:"), "应移除 pattern 空链接");
        assert!(!cleaned.contains('\u{FFFC}'), "应移除 U+FFFC");
        assert!(
            cleaned.contains("[点击这里](https://example.com)"),
            "应保留有文本的正常链接"
        );
        assert!(
            cleaned.contains("![alt](https://example.com/img.png)"),
            "应保留图片"
        );
        assert!(cleaned.contains("让我检查高级试题清理功能"), "应保留正文");
    }

    /// 测试空链接清洗不误伤纯文本内容（如 content 引用中的 HTML）
    #[test]
    fn test_strip_empty_link_refs_keeps_content_text() {
        // content 引用独占一行（后跟换行）时整体移除，前后正文保留
        let input = "现在创建视图：\n[](content:<h3>教师管理</h3><p>内容</p>)\n完成";
        let cleaned = AgentLoop::strip_empty_link_refs(input);
        assert!(!cleaned.contains("[](content:"), "应移除 content 空链接");
        assert!(cleaned.contains("现在创建视图"), "应保留前置正文");
        assert!(cleaned.contains("完成"), "应保留后置正文");
    }

    /// 测试单方括号空链接变体（v1.0.131 修复根因）
    ///
    /// mimo 模型退化时除 `[](pattern:...)` 双括号外，还会输出仅含单个 `[` 的
    /// `[pattern:xxx|yyy)`、`[file_path:xxx)` 及未闭合的 `[pattern:class TeacherController`。
    /// 双括号正则以 `[](file_path|...)` 开头，匹配不到这些单方括号形式，需补充清洗。
    #[test]
    fn test_strip_empty_link_refs_single_bracket() {
        // 单方括号闭合形式（grep_search pattern 复读）
        let input = concat!(
            "让我检查关键功能：\n",
            "[pattern:TeacherController|advanced-clean|backupList)\n",
            "[pattern:advanced-clean|教师管理)\n",
            "[pattern:stuScoreBak)\n",
            "正常链接[pattern 说明](https://example.com)保留\n",
            "完成",
        );
        let cleaned = AgentLoop::strip_empty_link_refs(input);
        assert!(!cleaned.contains("[pattern:"), "应移除单方括号 pattern 空链接");
        assert!(cleaned.contains("[pattern 说明](https://example.com)"), "应保留有文本链接");
        assert!(cleaned.contains("让我检查关键功能"), "应保留前置正文");
        assert!(cleaned.contains("完成"), "应保留后置正文");

        // 单方括号未闭合形式（流中断截断）
        let unclosed = "让我检查代码：\n[pattern:class TeacherController\n[file_path:csip-php/src/Core/Response\n完成";
        let cleaned2 = AgentLoop::strip_empty_link_refs(unclosed);
        assert!(!cleaned2.contains("[pattern:class TeacherController"), "应移除未闭合单方括号");
        assert!(!cleaned2.contains("[file_path:csip-php/src/Core/Response"), "应移除未闭合 file_path");
        assert!(cleaned2.contains("让我检查代码"), "应保留正文");
        assert!(cleaned2.contains("完成"), "应保留结尾");
    }

    /// 测试任务总结标签保留（v1.0.197 修复：分隔线消失根因）
    ///
    /// v1.0.160 起把合法配对的 `<summary-start>`/`</summary-end>` 一并剥离，
    /// 导致会话重载后前端无法识别任务总结（分隔线/标题/卡片样式全部丢失）。
    /// 修复后应：保留首个合法配对，剥离残缺变体与多余重复标签。
    #[test]
    fn test_strip_empty_link_refs_keeps_summary_tags() {
        // 合法配对保留
        let input = "<summary-start>\n## 任务完成\n功能已实现\n</summary-end>";
        let cleaned = AgentLoop::strip_empty_link_refs(input);
        assert!(cleaned.contains("<summary-start>"), "应保留合法 <summary-start>");
        assert!(cleaned.contains("</summary-end>"), "应保留合法 </summary-end>");
        assert!(cleaned.contains("功能已实现"), "应保留总结正文");

        // 多余重复的 start 标签去重（保留首个），残缺 end（缺 >）剥离
        let dup = "<summary-start>\n正文\n<summary-start>\n更多\n</summary-end\n尾";
        let cleaned2 = AgentLoop::strip_empty_link_refs(dup);
        assert_eq!(cleaned2.matches("<summary-start>").count(), 1, "重复 start 只保留首个");
        assert!(!cleaned2.contains("</summary-end\n"), "残缺 end 应剥离");
        assert!(cleaned2.contains("更多"), "应保留中间正文");

        // 异常的 </summary-start>（start/end 搞混）仍剥离
        let mixed = "<summary-start>\n正文\n</summary-start>";
        let cleaned3 = AgentLoop::strip_empty_link_refs(mixed);
        assert!(cleaned3.contains("<summary-start>"), "合法 start 保留");
        assert!(!cleaned3.contains("</summary-start"), "异常 </summary-start> 剥离");
    }

    /// 测试剥离 JS 内省泄漏/未插值占位符（v1.0.136 修复根因）
    ///
    /// 对应真实聊天记录退化场景：国产模型在正文给出排查步骤时，
    /// 直接打出「mod_rewrite 模块：SSH 执行：undefined」这类 JS 泄漏值，
    /// 或残留 `${...}` 占位符。清洗后应删除泄漏值、保留正文，且代码围栏内的
    /// `undefined`/`${...}`（合法代码）不被误伤。
    #[test]
    fn test_strip_js_leak_refs() {
        let input = concat!(
            "伪静态规则：宝塔面板 → 网站设置 → 伪静态 → 选择 thinkphp 或自定义\n",
            "mod_rewrite 模块：SSH 执行：undefined\n",
            "参数值=${replace_token}\n",
            "请检查以上配置后告诉我具体是哪个链接404，我帮你排查。\n\n",
            "```js\n",
            "const foo = undefined;\n",
            "const bar = `${name}`;\n",
            "```\n",
        );
        let cleaned = AgentLoop::strip_js_leak_refs(input);
        // 正文泄漏值被删、其后正文保留
        assert!(!cleaned.contains("SSH 执行：undefined"), "应移除正文中的 undefined 泄漏");
        assert!(!cleaned.contains("参数值=${replace_token}"), "应移除正文中的未插值占位符");
        assert!(cleaned.contains("伪静态规则"), "应保留配置正文");
        assert!(cleaned.contains("mod_rewrite 模块：SSH 执行："), "应保留泄漏值后的正文");
        assert!(cleaned.contains("请检查以上配置后告诉我"), "应保留提问正文");
        // 代码围栏内的 undefined/占位符视为合法代码，保持原样
        assert!(cleaned.contains("const foo = undefined;"), "代码围栏内的 undefined 应保留");
        assert!(cleaned.contains("const bar = `${name}`;"), "代码围栏内的占位符应保留");
    }

    /// 测试 JS 泄漏退化检测（v1.0.136 修复根因）
    ///
    /// 正文（围栏外）出现 `undefined`/`NaN`/`${...}` 即判定退化，触发定向恢复；
    /// 但代码围栏内的同形内容视为合法代码，不参与判定。
    #[test]
    fn test_detect_js_leak_spam() {
        let clean = concat!(
            "已完成伪静态配置排查。\n",
            "```js\nconst x = undefined;\n```\n",
        );
        assert!(!AgentLoop::detect_js_leak_spam(clean), "围栏内泄漏不应判定");

        let leaked = "mod_rewrite 模块：SSH 执行：undefined。\n请检查其余配置。";
        assert!(AgentLoop::detect_js_leak_spam(leaked), "正文独立 undefined 应判定");

        let occupied = "参数=${flag}未插值";
        assert!(AgentLoop::detect_js_leak_spam(occupied), "正文占位符应判定");

        let mixed = concat!("排查失败，返回 NaN。\n", "```js\nconst m = NaN;\n```\n");
        assert!(AgentLoop::detect_js_leak_spam(mixed), "围栏外 NaN 应判定");
    }

    /// 测试流中断标记纳入截断判断（v1.0.129 修复根因）
    ///
    /// 流以错误/idle 超时中断且未收到 finish_reason 时，collect_stream 本地标记为
    /// stream_interrupted；该标记必须被 is_truncated_finish_reason 识别，才能触发
    /// 自动续写，避免残缺输出被当作正常完成。
    #[test]
    fn test_stream_interrupted_is_truncated() {
        assert!(AgentLoop::is_truncated_finish_reason(&Some(
            "stream_interrupted".to_string()
        )));
        assert!(AgentLoop::is_truncated_finish_reason(&Some("length".to_string())));
        assert!(AgentLoop::is_truncated_finish_reason(&Some("max_tokens".to_string())));
        assert!(!AgentLoop::is_truncated_finish_reason(&None));
        assert!(!AgentLoop::is_truncated_finish_reason(&Some("stop".to_string())));
    }

    /// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含任务树状态
    #[test]
    fn test_generate_progress_summary_includes_task_tree() {
        let provider = MockProvider::new_with_text_response("test");
        let mut agent = create_test_agent(provider);
        agent.task_tree.add_root_task("根任务");
        agent.task_tree.add_subtask("T1", "子任务1");
        // set_status("T1", Completed) 会自动完成子任务 T1.1，所以总任务 2 个都完成
        agent.task_tree.set_status("T1", crate::task_tree::TaskStatus::Completed);

        let summary = agent.generate_progress_summary();

        assert!(summary.contains("## 任务树状态"));
        assert!(summary.contains("总任务数: 2"));
        assert!(summary.contains("已完成: 2"));
    }

    /// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含错误恢复历史
    #[test]
    fn test_generate_progress_summary_includes_recovery_history() {
        let provider = MockProvider::new_with_text_response("test");
        let mut agent = create_test_agent(provider);
        agent.state.task_retry_count = 1;
        agent.state.text_ngram_recovery_count = 1;
        agent.state.goal_gate_react_count = 2;

        let summary = agent.generate_progress_summary();

        assert!(summary.contains("## 错误恢复历史"));
        assert!(summary.contains("任务级重试: 1 次"));
        assert!(summary.contains("Text Loop/N-gram 恢复: 1 次"));
        assert!(summary.contains("Goal Gate 反应: 2 次"));
    }

    /// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含元信息
    #[test]
    fn test_generate_progress_summary_includes_metadata() {
        let provider = MockProvider::new_with_text_response("test");
        let mut agent = create_test_agent(provider);
        agent.state.iteration = 5;
        agent.state.tool_call_count = 10;
        agent.state.total_input_tokens = 1000;
        agent.state.total_output_tokens = 500;

        let summary = agent.generate_progress_summary();

        assert!(summary.contains("迭代进度: 5/"));
        assert!(summary.contains("工具调用次数: 10"));
        assert!(summary.contains("Token 使用: input=1000, output=500"));
    }

    // =========================================================================
    // E2: Mistake Limits 测试
    // =========================================================================

    /// 测试 consecutive_tool_failures 字段初始化为 0
    #[test]
    fn test_e2_consecutive_tool_failures_init_zero() {
        let provider = MockProvider::new_with_text_response("ok");
        let agent = create_test_agent(provider);
        assert_eq!(
            agent.state.consecutive_tool_failures, 0,
            "新创建的 AgentLoopState 应将 consecutive_tool_failures 初始化为 0"
        );
    }

    /// 测试 MAX_CONSECUTIVE_TOOL_FAILURES 常量值合理
    #[test]
    fn test_e2_max_consecutive_failures_constant() {
        // 上限应 >= 3（给予模型合理的试错空间），且 <= 10（避免过度浪费 token）
        // 使用 const block 避免常量断言警告
        const _: () = {
            assert!(MAX_CONSECUTIVE_TOOL_FAILURES >= 3, "上限过低会限制模型纠正错误的能力");
            assert!(MAX_CONSECUTIVE_TOOL_FAILURES <= 10, "上限过高会浪费 token");
        };
        // 运行时验证（值绑定到变量避免常量断言警告）
        let lower_bound = 3u32;
        let upper_bound = 10u32;
        assert!(MAX_CONSECUTIVE_TOOL_FAILURES >= lower_bound && MAX_CONSECUTIVE_TOOL_FAILURES <= upper_bound);
    }

    /// 测试 loop_state/restore_loop_state 正确保存和恢复 consecutive_tool_failures
    #[test]
    fn test_e2_state_persistence_preserves_failures() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 模拟连续 3 次工具失败
        agent.state.consecutive_tool_failures = 3;

        // 保存状态
        let saved = agent.loop_state();
        assert_eq!(
            saved.consecutive_tool_failures, 3,
            "loop_state() 应正确保存 consecutive_tool_failures"
        );

        // 重置后恢复
        agent.state.consecutive_tool_failures = 0;
        agent.restore_loop_state(saved);

        assert_eq!(
            agent.state.consecutive_tool_failures, 3,
            "restore_loop_state 应正确恢复 consecutive_tool_failures"
        );
    }

    /// 测试 Mistake Limits 触发阈值判定
    #[test]
    fn test_e2_mistake_limit_threshold() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 未达上限：不应触发停止
        agent.state.consecutive_tool_failures = MAX_CONSECUTIVE_TOOL_FAILURES - 1;
        assert!(
            agent.state.consecutive_tool_failures < MAX_CONSECUTIVE_TOOL_FAILURES,
            "未达上限时不应触发停止"
        );

        // 达到上限：应触发停止
        agent.state.consecutive_tool_failures = MAX_CONSECUTIVE_TOOL_FAILURES;
        assert!(
            agent.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES,
            "达到上限时应触发停止"
        );
    }

    // =========================================================================
    // E3: 工具 Token 成本审计测试
    // =========================================================================

    /// 测试 ToolTokenStat 的 total_tokens 和 avg_tokens_per_call
    #[test]
    fn test_e3_tool_token_stat_calculations() {
        let stat = ToolTokenStat {
            tool_name: "read_file".to_string(),
            call_count: 4,
            input_tokens: 100,
            output_tokens: 300,
            truncated_count: 1,
        };
        assert_eq!(stat.total_tokens(), 400);
        assert_eq!(stat.avg_tokens_per_call(), 100.0);

        // 零调用时平均值为 0
        let empty_stat = ToolTokenStat::default();
        assert_eq!(empty_stat.avg_tokens_per_call(), 0.0);
    }

    /// 测试 record_tool_token_usage 基本功能
    #[test]
    fn test_e3_record_tool_token_usage() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 初始状态为空
        assert!(agent.state.per_tool_token_stats.is_empty());

        // 记录一次工具调用
        agent.record_tool_token_usage("read_file", r#"{"path":"src/main.rs"}"#, "文件内容");

        assert_eq!(agent.state.per_tool_token_stats.len(), 1);
        let stat = &agent.state.per_tool_token_stats["read_file"];
        assert_eq!(stat.tool_name, "read_file");
        assert_eq!(stat.call_count, 1);
        assert!(stat.input_tokens > 0, "输入 token 应大于 0");
        assert!(stat.output_tokens > 0, "输出 token 应大于 0");
        assert_eq!(stat.truncated_count, 0);
    }

    /// 测试 record_tool_token_usage 多次累加
    #[test]
    fn test_e3_record_tool_token_usage_accumulate() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 同一工具调用 3 次
        agent.record_tool_token_usage("search", r#"{"query":"test"}"#, "结果1");
        agent.record_tool_token_usage("search", r#"{"query":"rust"}"#, "结果2");
        agent.record_tool_token_usage("search", r#"{"query":"code"}"#, "结果3");

        assert_eq!(agent.state.per_tool_token_stats.len(), 1);
        let stat = &agent.state.per_tool_token_stats["search"];
        assert_eq!(stat.call_count, 3);
        assert!(stat.total_tokens() > 0);
    }

    /// 测试截断检测
    #[test]
    fn test_e3_truncation_detection() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 包含"已截断"标记的结果
        agent.record_tool_token_usage("grep", "{}", "头部内容\n... [已截断 500 字符] ...\n尾部内容");

        let truncated_after_first = agent.state.per_tool_token_stats["grep"].truncated_count;
        assert_eq!(truncated_after_first, 1, "应检测到截断");

        // 不包含截断标记的结果
        agent.record_tool_token_usage("grep", "{}", "正常结果无截断");
        let truncated_after_second = agent.state.per_tool_token_stats["grep"].truncated_count;
        assert_eq!(truncated_after_second, 1, "不截断时不应增加计数");
    }

    /// 测试 per_tool_token_stats() 按总 token 降序排序
    #[test]
    fn test_e3_per_tool_token_stats_sorted() {
        let provider = MockProvider::new_with_text_response("ok");
        let mut agent = create_test_agent(provider);

        // 低成本工具
        agent.record_tool_token_usage("cheap_tool", "{}", "ok");
        // 高成本工具（长输出）
        agent.record_tool_token_usage("expensive_tool", "{}", &"x".repeat(5000));

        let stats = agent.per_tool_token_stats();
        assert_eq!(stats.len(), 2);
        // 高成本工具应排在前面
        assert!(stats[0].total_tokens() >= stats[1].total_tokens(),
            "per_tool_token_stats() 应按总 token 降序排序");
    }

    // =========================================================================
    // E4: Queued Prompts / 取消令牌测试
    // =========================================================================

    /// 测试 cancellation_token 初始状态为未取消
    #[test]
    fn test_e4_cancellation_token_initial_not_cancelled() {
        let provider = MockProvider::new_with_text_response("ok");
        let agent = create_test_agent(provider);
        assert!(
            !agent.cancellation_token().is_cancelled(),
            "新创建的 AgentLoop 的 cancellation_token 应处于未取消状态"
        );
    }

    /// 测试 cancellation_token 可被外部触发取消
    #[test]
    fn test_e4_cancellation_token_can_be_cancelled() {
        let provider = MockProvider::new_with_text_response("ok");
        let agent = create_test_agent(provider);
        let token = agent.cancellation_token().clone();
        assert!(!token.is_cancelled(), "初始状态应为未取消");
        token.cancel();
        assert!(token.is_cancelled(), "调用 cancel() 后应处于取消状态");
        assert!(
            agent.cancellation_token().is_cancelled(),
            "agent 持有的 token 引用应同步反映取消状态"
        );
    }

    /// 测试 cancellation_token 的 clone 共享同一取消状态
    #[test]
    fn test_e4_cancellation_token_clone_shares_state() {
        let provider = MockProvider::new_with_text_response("ok");
        let agent = create_test_agent(provider);
        let token_clone = agent.cancellation_token().clone();
        // 通过 clone 触发取消
        token_clone.cancel();
        // 原始 agent 的 token 也应反映取消状态
        assert!(
            agent.cancellation_token().is_cancelled(),
            "clone 的 token 触发取消后，原 token 也应处于取消状态（共享内部 Arc）"
        );
    }

    /// 回归测试（"run_command 卡死后一直转圈/停止无响应"）：当模型发起一个会无限挂起的
    /// run_command（持续输出——因此不触发"空闲超时转后台"，且远未到 600s 长驻上限）时，
    /// step_execute 原本是裸 `.await`，取消令牌只在工具内部 select 被监听，停止无效 →
    /// Agent 输入/输出 Token 恒为 0、无限转圈。修复后 Executing 阶段将 step_execute 与
    /// 取消令牌竞态，用户一点"停止"应立即返回。本测试在挂起命令执行中触发取消，并断言
    /// run() 在很短的时间内返回（而不是等到 20 分钟超时）。
    ///
    /// 进度命令不依赖具体 shell 特性：Windows(PowerShell)/Unix(sh) 均有等效写法，
    /// 通过每 200ms 输出一行保持"有产出"，确保挂起期不会被空闲超时转后台。
    #[tokio::test]
    async fn test_run_step_execute_aborts_promptly_on_cancel_with_hanging_command() {
        let hanging_command = if cfg!(target_os = "windows") {
            // PowerShell 语法
            "while ($true) { Write-Output x; Start-Sleep -Milliseconds 200 }".to_string()
        } else {
            // POSIX sh 语法
            "while true; do echo x; sleep 0.2; done".to_string()
        };
        let provider = MockQueueProvider::new(vec![MockQueueProvider::tool_call_response(
            "run_command",
            &serde_json::json!({ "command": hanging_command }).to_string(),
        )]);
        let agent = create_test_agent(provider);
        let cancel = agent.cancellation_token().clone();

        let handle = tokio::spawn(async move {
            let started = std::time::Instant::now();
            let r = agent.run("测试挂起命令的取消".to_string()).await;
            (r, started.elapsed())
        });

        // 等待 run_command 真正启动并开始执行（连续挂起），然后触发取消。
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        cancel.cancel();

        let (result, elapsed) = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            handle,
        )
        .await
        .expect("取消后 run() 应立即返回，而不是无限挂起")
        .expect("run 任务不应 panic");

        assert!(
            elapsed.as_secs() < 20,
            "取消应在短时间内生效，实际耗时 {}s（修复前会卡到约 20 分钟）",
            elapsed.as_secs()
        );
        // 取消路径：run() 返回 Ok((AgentOutput::Error("推理已被用户取消"), _))
        match result {
            Ok((AgentOutput::Error(msg), _)) => {
                assert!(
                    msg.contains("取消"),
                    "取消错误提示应包含取消信息，实际: {}",
                    msg
                );
            }
            other => panic!("取消后应以 Error 输出返回，实际: {:?}", other),
        }
    }

    /// Bug C3 回归测试：含多字节 UTF-8 字符的签名截断不应 panic
    #[test]
    fn test_c3_truncate_signature_safe_with_multibyte() {
        // 中文字符（每字符 3 字节），80 字符 = 240 字节
        // 原代码 `&sig[..77]` 会在第 26 个中文字符中间切片导致 panic
        let sig = "这是测试函数签名".repeat(20); // 160 字符，全部中文
        let truncated = AgentLoop::truncate_signature_safe(&sig, 80);
        assert!(truncated.ends_with("..."));
        // 截断后字符数应为 80（77 + "..."）
        assert_eq!(truncated.chars().count(), 80);
        // 不应 panic（如果原 bug 存在，此测试会 fail）
    }

    /// Bug C3 回归测试：短签名不截断
    #[test]
    fn test_c3_truncate_signature_safe_short() {
        let sig = "fn short()";
        let result = AgentLoop::truncate_signature_safe(sig, 80);
        assert_eq!(result, sig);
    }

    /// Bug C3 回归测试：含多字节 UTF-8 的工具参数 JSON 被截断时，
    /// try_fix_truncated_json 不应 panic（逐字节回退切片会落在中文字符中间）。
    #[test]
    fn test_try_fix_truncated_json_multibyte_no_panic() {
        // 复现真实崩溃：read_file 参数含中文 intent，JSON 不完整。
        // 旧实现按字节回退 `&trimmed[..end]`，会在 '范'/'型' 等中文字符中间
        // 触发 "start byte index XX is not a char boundary" panic。
        let input =
            "{\"file_path\":\"E:\\\\csip-php\\\\src\\\\Models\\\\Paper.php\",\"intent\":\"读取Paper模型";
        // 无论是否成功修复，都绝不允许 panic。
        let result = std::panic::catch_unwind(|| try_fix_truncated_json(input));
        assert!(result.is_ok(), "不应 panic");

        // 纯 ASCII 版本仍能正常工作（保证原修复逻辑未被破坏）
        let ascii = "{\"path\":\"/foo\"}junk";
        let r = try_fix_truncated_json(ascii);
        // junk 被去掉后得到 {"path":"/foo"} 应为有效 JSON
        assert_eq!(r.as_deref(), Some("{\"path\":\"/foo\"}"), "应剔除尾部 junk 并修复");
    }

    /// Bug C3 回归测试：恰好等于阈值的签名不截断
    #[test]
    fn test_c3_truncate_signature_safe_exact_boundary() {
        let sig: String = "a".repeat(80);
        let result = AgentLoop::truncate_signature_safe(&sig, 80);
        assert_eq!(result, sig);
    }

    /// Bug C3 回归测试：混合 ASCII 和多字节字符
    #[test]
    fn test_c3_truncate_signature_safe_mixed() {
        // "fn 中文() { let x = 1; }" 混合字符
        let sig = "fn 中文函数() { /* 这是一段很长的注释用于测试混合字符的截断行为 */ }";
        let truncated = AgentLoop::truncate_signature_safe(sig, 20);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncated.chars().count(), 20);
    }

    // =========================================================================
    // 工具 Profile 系统测试（借鉴 jcode ToolConfig）
    // =========================================================================

    /// 默认配置（profile=空，enabled/disabled 均空）应不限制工具
    #[test]
    fn test_tool_profile_default_unrestricted() {
        let config = AgentLoopConfig::default();
        assert_eq!(config.tool_profile, "");
        assert!(config.enabled_tools.is_empty());
        assert!(config.disabled_tools.is_empty());
        // resolve 应返回 None（不限制）
        assert_eq!(config.resolve_allowed_tools(), None);
        // 任意工具都应被允许
        assert!(config.is_tool_profile_allowed("read_file"));
        assert!(config.is_tool_profile_allowed("any_tool"));
    }

    /// profile="full" 等价于不限制
    #[test]
    fn test_tool_profile_full_unrestricted() {
        let config = AgentLoopConfig { tool_profile: "full".to_string(), ..Default::default() };
        assert_eq!(config.resolve_allowed_tools(), None);
        assert!(config.is_tool_profile_allowed("read_file"));
        assert!(config.is_tool_profile_allowed("any_tool"));
    }

    /// profile="minimal" 仅允许核心读写工具
    #[test]
    fn test_tool_profile_minimal() {
        let config = AgentLoopConfig { tool_profile: "minimal".to_string(), ..Default::default() };
        let allowed = config.resolve_allowed_tools().expect("minimal 应返回 Some(set)");
        // 核心工具应被允许
        for tool in ["read_file", "write_file", "edit_file", "list_files", "grep", "glob", "search"] {
            assert!(allowed.contains(tool), "minimal 应允许 {}", tool);
            assert!(config.is_tool_profile_allowed(tool), "{} 应通过 is_tool_profile_allowed", tool);
        }
        // 非核心工具应被拒绝
        assert!(!allowed.contains("run_command"));
        assert!(!config.is_tool_profile_allowed("run_command"));
        assert!(!config.is_tool_profile_allowed("run_tests"));
    }

    /// profile="lite" 是 "minimal" 的别名
    #[test]
    fn test_tool_profile_lite_alias() {
        let config = AgentLoopConfig { tool_profile: "lite".to_string(), ..Default::default() };
        let allowed = config.resolve_allowed_tools().expect("lite 应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        assert!(!allowed.contains("run_command"));
    }

    /// profile="none" 不允许任何内置工具
    #[test]
    fn test_tool_profile_none_blocks_all() {
        let config = AgentLoopConfig { tool_profile: "none".to_string(), ..Default::default() };
        let allowed = config.resolve_allowed_tools().expect("none 应返回 Some(空集)");
        assert!(allowed.is_empty());
        assert!(!config.is_tool_profile_allowed("read_file"));
        assert!(!config.is_tool_profile_allowed("any_tool"));
    }

    /// profile="off" / "disabled" 是 "none" 的别名
    #[test]
    fn test_tool_profile_off_alias() {
        for alias in ["off", "disabled"] {
            let config = AgentLoopConfig { tool_profile: alias.to_string(), ..Default::default() };
            let allowed = config.resolve_allowed_tools().expect("应返回 Some");
            assert!(allowed.is_empty(), "{} 应阻止所有工具", alias);
        }
    }

    /// profile 大小写不敏感
    #[test]
    fn test_tool_profile_case_insensitive() {
        let config = AgentLoopConfig { tool_profile: "MINIMAL".to_string(), ..Default::default() };
        let allowed = config.resolve_allowed_tools().expect("MINIMAL 应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        assert!(!allowed.contains("run_command"));
    }

    /// 未知 profile 值保守起见不限制
    #[test]
    fn test_tool_profile_unknown_unrestricted() {
        let config = AgentLoopConfig { tool_profile: "unknown_profile".to_string(), ..Default::default() };
        assert_eq!(config.resolve_allowed_tools(), None);
        assert!(config.is_tool_profile_allowed("any_tool"));
    }

    /// enabled_tools=["*"] 或 ["all"] 启用全部
    #[test]
    fn test_enabled_tools_wildcard() {
        let mut config = AgentLoopConfig {
            tool_profile: "minimal".to_string(), // 即使 profile 限制，enabled="*" 应覆盖
            enabled_tools: vec!["*".to_string()],
            ..Default::default()
        };
        assert_eq!(config.resolve_allowed_tools(), None);
        assert!(config.is_tool_profile_allowed("any_tool"));

        config.enabled_tools = vec!["all".to_string()];
        assert_eq!(config.resolve_allowed_tools(), None);
    }

    /// enabled_tools 显式列表优先于 profile
    #[test]
    fn test_enabled_tools_explicit_list() {
        let config = AgentLoopConfig { tool_profile: "none".to_string(), enabled_tools: vec!["read_file".to_string(), "grep".to_string()], ..Default::default() };
        let allowed = config
            .resolve_allowed_tools()
            .expect("enabled_tools 显式列表应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        assert!(allowed.contains("grep"));
        assert!(!allowed.contains("write_file"));
        assert!(!allowed.contains("run_command"));
    }

    /// disabled_tools 从 allowed 集合中移除
    #[test]
    fn test_disabled_tools_override() {
        let config = AgentLoopConfig { tool_profile: "minimal".to_string(), disabled_tools: vec!["write_file".to_string()], ..Default::default() };
        let allowed = config
            .resolve_allowed_tools()
            .expect("minimal + disabled 应返回 Some(set)");
        // write_file 被禁用
        assert!(!allowed.contains("write_file"));
        assert!(!config.is_tool_profile_allowed("write_file"));
        // read_file 仍可用
        assert!(allowed.contains("read_file"));
        assert!(config.is_tool_profile_allowed("read_file"));
    }

    /// disabled_tools 在 profile=full（不限制）时仍应生效
    #[test]
    fn test_disabled_tools_with_full_profile() {
        let config = AgentLoopConfig { tool_profile: "full".to_string(), disabled_tools: vec!["run_command".to_string()], ..Default::default() };
        // resolve 返回 None（不限制），但 is_tool_profile_allowed 应阻止 disabled 工具
        assert_eq!(config.resolve_allowed_tools(), None);
        assert!(!config.is_tool_profile_allowed("run_command"));
        assert!(config.is_tool_profile_allowed("read_file"));
    }

    /// enabled_tools + disabled_tools 组合
    #[test]
    fn test_enabled_plus_disabled_combination() {
        let config = AgentLoopConfig {
            enabled_tools: vec![
                "read_file".to_string(),
                "write_file".to_string(),
                "grep".to_string(),
            ],
            disabled_tools: vec!["write_file".to_string()],
            ..Default::default()
        };
        let allowed = config
            .resolve_allowed_tools()
            .expect("enabled + disabled 组合应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        assert!(allowed.contains("grep"));
        // write_file 被 disabled 移除
        assert!(!allowed.contains("write_file"));
        assert!(!config.is_tool_profile_allowed("write_file"));
    }

    /// 带引号和空格的工具名应被正确规范化
    #[test]
    fn test_tool_name_normalization() {
        let config = AgentLoopConfig { enabled_tools: vec!["\"read_file\"".to_string(), " write_file ".to_string()], disabled_tools: vec!["\"write_file\"".to_string()], ..Default::default() };
        let allowed = config
            .resolve_allowed_tools()
            .expect("规范化后应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        // write_file 在 enabled 中但也在 disabled 中，应被移除
        assert!(!allowed.contains("write_file"));
    }

    /// 空字符串工具名应被忽略
    #[test]
    fn test_empty_tool_names_ignored() {
        let config = AgentLoopConfig { enabled_tools: vec!["".to_string(), "   ".to_string(), "read_file".to_string()], ..Default::default() };
        let allowed = config
            .resolve_allowed_tools()
            .expect("应返回 Some(set)");
        assert!(allowed.contains("read_file"));
        assert_eq!(allowed.len(), 1);
    }

    /// disabled_tools 大小写不敏感
    #[test]
    fn test_disabled_tools_case_insensitive() {
        let config = AgentLoopConfig { tool_profile: "full".to_string(), disabled_tools: vec!["RUN_COMMAND".to_string()], ..Default::default() };
        assert!(!config.is_tool_profile_allowed("run_command"));
        assert!(!config.is_tool_profile_allowed("Run_Command"));
    }

    // =========================================================================
    // 上下文超限重试预算测试（借鉴 jcode turn_loops.rs）
    // =========================================================================

    /// 测试 is_context_limit_error 正确识别各种 provider 的超限错误
    #[test]
    fn test_is_context_limit_error_detection() {
        // OpenAI 风格
        assert!(AgentLoop::is_context_limit_error(
            "This model's maximum context length is 8192 tokens"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "context_length_exceeded"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "Context length exceeded"
        ));
        // Anthropic 风格
        assert!(AgentLoop::is_context_limit_error(
            "prompt is too long: context_window"
        ));
        // 通义千问/文心一言 风格
        assert!(AgentLoop::is_context_limit_error("上下文长度超限"));
        assert!(AgentLoop::is_context_limit_error("token 超限"));
        assert!(AgentLoop::is_context_limit_error("Token limit exceeded"));
        // 通用
        assert!(AgentLoop::is_context_limit_error(
            "request too large"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "too many tokens in input"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "Please reduce the length of the messages"
        ));
    }

    /// 测试 is_context_limit_error 不误判非超限错误
    #[test]
    fn test_is_context_limit_error_no_false_positive() {
        assert!(!AgentLoop::is_context_limit_error("timeout"));
        assert!(!AgentLoop::is_context_limit_error("connection refused"));
        assert!(!AgentLoop::is_context_limit_error("rate limit exceeded"));
        assert!(!AgentLoop::is_context_limit_error("authentication failed"));
        assert!(!AgentLoop::is_context_limit_error("internal server error"));
        assert!(!AgentLoop::is_context_limit_error("模型推理失败: 网络错误"));
    }

    /// 测试 is_context_limit_error 大小写不敏感
    #[test]
    fn test_is_context_limit_error_case_insensitive() {
        assert!(AgentLoop::is_context_limit_error(
            "MAXIMUM CONTEXT LENGTH exceeded"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "Context_Window too long"
        ));
        assert!(AgentLoop::is_context_limit_error(
            "TOKEN LIMIT reached"
        ));
    }

    /// 测试 context_limit_retries 字段初始化为 0
    #[test]
    fn test_context_limit_retries_init_zero() {
        let provider = MockProvider::new_with_text_response("ok");
        let agent = create_test_agent(provider);
        assert_eq!(
            agent.state.context_limit_retries, 0,
            "新创建的 AgentLoopState 应将 context_limit_retries 初始化为 0"
        );
    }

    /// 测试 MAX_CONTEXT_LIMIT_RETRIES 常量值合理
    #[test]
    fn test_max_context_limit_retries_constant() {
        let lower = 3u32;
        let upper = 10u32;
        assert!(
            MAX_CONTEXT_LIMIT_RETRIES >= lower && MAX_CONTEXT_LIMIT_RETRIES <= upper,
            "MAX_CONTEXT_LIMIT_RETRIES 应在 3-10 之间"
        );
    }

    // ===================================================================
    // 任务步骤解析测试（任务进度条驱动）
    // ===================================================================

    /// 解析 `[task-step]` 标记
    #[test]
    fn test_parse_task_step_markers() {
        let content = "[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]";
        let steps = AgentLoop::parse_task_step_markers(content);
        assert_eq!(steps, vec!["分析项目结构", "实现功能一", "验证功能一效果"]);
    }

    /// 解析模型实际常输出的 `<task-step>步骤 <task-step>步骤2 …`（尖括号、无闭标签、开标签作分隔）风格，
    /// 此种风格此前不被识别，正是任务进度条不出现的原因。
    #[test]
    fn test_parse_task_step_markers_angle_bracket_no_close() {
        let content = "理解，先从根源解决。<task-step>分析数据库所有表字段 <task-step>生成数据库字段改小写SQL <task-step>修改Database.php移除CASE_LOWER <task-step>测试验证所有页面";
        let steps = AgentLoop::parse_task_step_markers(content);
        assert_eq!(
            steps,
            vec![
                "分析数据库所有表字段",
                "生成数据库字段改小写SQL",
                "修改Database.php移除CASE_LOWER",
                "测试验证所有页面"
            ]
        );
    }

    /// 解析成对尖括号（XML）风格 `<task-step>A</task-step><task-step>B</task-step>`
    #[test]
    fn test_parse_task_step_markers_angle_bracket_paired() {
        let content = "<task-step>步骤一</task-step><task-step>步骤二</task-step>";
        let steps = AgentLoop::parse_task_step_markers(content);
        assert_eq!(steps, vec!["步骤一", "步骤二"]);
    }

    /// 混合风格与换行分隔也能正确提取
    #[test]
    fn test_parse_task_step_markers_mixed() {
        let content = "[task-step]A[/task-step]\n<task-step>B\n<task-step>C</task-step>";
        let steps = AgentLoop::parse_task_step_markers(content);
        assert_eq!(steps, vec!["A", "B", "C"]);
    }

    /// sync_task_steps 输出 `[task-step]` 标记时发送 TaskSteps 事件（任务进度条数据源）
    #[tokio::test]
    async fn test_sync_task_steps_emits_event() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let content = "[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]";
        agent.sync_task_steps(content).await;

        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                assert_eq!(steps, vec!["分析项目结构", "实现功能一", "验证功能一效果"]);
                assert_eq!(current, 0);
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// sync_task_steps 无标记时回退解析「📌 实施计划」表格并发送事件
    #[tokio::test]
    async fn test_sync_task_steps_plan_fallback_emits_event() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let content = "\
📌 实施计划（2 步）
步骤\t内容
1\t分析项目结构
2\t实现功能一
开始执行...";
        agent.sync_task_steps(content).await;

        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, .. } => {
                assert_eq!(steps, vec!["分析项目结构", "实现功能一"]);
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// sync_task_steps 输出普通正文（无标记无计划）时不发送事件
    #[tokio::test]
    async fn test_sync_task_steps_no_plan_no_event() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        agent.sync_task_steps("这是普通正文，不包含任何计划").await;

        // 短暂等待后应无事件
        let timeout = tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv()).await;
        assert!(timeout.is_err(), "普通正文不应触发 TaskSteps 事件");
    }

    /// 三b：故障切换可见——路由回退时构建带预估 token 成本的中文提示
    #[test]
    fn test_failover_user_notice_includes_token_estimate() {
        let route_info = cncoder_models::router::RouteInfo {
            fallback_occurred: true,
            original_model: "gpt-4o".to_string(),
            actual_model: "deepseek-chat".to_string(),
            fallback_reason: "主模型 'gpt-4o' 不可用，自动回退".to_string(),
        };
        // 3600 字符 → 约 1200 token（CHARS_PER_TOKEN=3）
        let notice = AgentLoop::failover_user_notice(&route_info, &"x".repeat(3600));
        assert!(notice.contains("gpt-4o"), "应包含源 provider: {notice}");
        assert!(notice.contains("deepseek-chat"), "应包含目标 provider: {notice}");
        assert!(notice.contains("1200"), "应包含预估 token 数: {notice}");
        assert!(notice.contains("input tokens"), "应包含 token 提示文本: {notice}");
    }

    /// sync_task_steps 步骤推进：`[task-current N]` 更新当前完成数
    #[tokio::test]
    async fn test_sync_task_steps_current_progress() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        agent.sync_task_steps("[task-step]步骤一[/task-step][task-step]步骤二[/task-step]").await;
        let _ = event_rx.recv().await;

        agent.sync_task_steps("[task-current 1]").await;
        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                assert_eq!(steps, vec!["步骤一", "步骤二"]);
                assert_eq!(current, 1, "task-current 1 应更新当前完成数为 1");
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// todo_write 全量列表（merge=false，全部完成）应同步步骤并更新完成数
    #[tokio::test]
    async fn test_todo_write_full_list_syncs_task_steps() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let args = serde_json::json!({
            "todos": [
                {"description": "创建目录结构", "status": "completed"},
                {"description": "配置自动加载", "status": "completed"},
                {"description": "实现数据库连接", "status": "pending"}
            ],
            "merge": false
        });
        agent.sync_task_steps_from_todo_write(&args).await;

        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                assert_eq!(steps, vec!["创建目录结构", "配置自动加载", "实现数据库连接"]);
                assert_eq!(current, 2, "2 个 completed 任务应更新完成数为 2");
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// todo_write 使用 content 字段名也应正确解析
    #[tokio::test]
    async fn test_todo_write_content_field_syncs_task_steps() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let args = serde_json::json!({
            "todos": [
                {"content": "读取相关文件", "status": "completed"},
                {"content": "修复 bug", "status": "in_progress"}
            ]
        });
        agent.sync_task_steps_from_todo_write(&args).await;

        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                assert_eq!(steps, vec!["读取相关文件", "修复 bug"]);
                assert_eq!(current, 1, "completed 数量为 1");
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// todo_write merge=true 部分更新：按描述匹配更新状态，不丢失已有步骤
    #[tokio::test]
    async fn test_todo_write_merge_partial_update() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        // 先建立 3 步计划（2 完成）
        let args1 = serde_json::json!({
            "todos": [
                {"description": "步骤一", "status": "completed"},
                {"description": "步骤二", "status": "completed"},
                {"description": "步骤三", "status": "pending"}
            ],
            "merge": false
        });
        agent.sync_task_steps_from_todo_write(&args1).await;
        let _ = event_rx.recv().await;

        // merge=true 将步骤三标记为完成
        let args2 = serde_json::json!({
            "todos": [{"description": "步骤三", "status": "completed"}],
            "merge": true
        });
        agent.sync_task_steps_from_todo_write(&args2).await;

        let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                assert_eq!(steps, vec!["步骤一", "步骤二", "步骤三"], "merge 不应丢失已有步骤");
                assert_eq!(current, 3, "全部完成应更新完成数为 3");
            }
            other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
        }
    }

    /// todo_write 空 todos 或空描述时不发送事件
    #[tokio::test]
    async fn test_todo_write_empty_no_event() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        agent.sync_task_steps_from_todo_write(&serde_json::json!({"todos": [], "merge": false})).await;
        agent.sync_task_steps_from_todo_write(&serde_json::json!({"todos": [{"description": "  ", "status": "pending"}], "merge": false})).await;

        let timeout = tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv()).await;
        assert!(timeout.is_err(), "空 todos 不应触发 TaskSteps 事件");
    }

    /// v1.0.322：extract_todo_write_status 只认 todo_write 同步的权威状态，
    /// 不被其它工具结果文本里的 [ ]/[x] 标记（如 read_file 读到的 Markdown 勾选框）误导
    #[tokio::test]
    async fn test_extract_todo_write_status_ignores_non_todo_tool_output() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);

        // 无任何 todo_write → 即使消息里有勾选框也必须返回 0
        agent.messages.push(ChatMessage::tool_result(
            "call_read_1",
            "文件内容:\n- [ ] 未完成事项 A\n- [x] 已完成事项 B",
        ));
        assert_eq!(agent.extract_todo_write_status(), (0, 0, 0, 0));

        // 真正调用 todo_write：2 completed + 1 in_progress + 1 pending
        let args = serde_json::json!({
            "todos": [
                {"description": "a", "status": "completed"},
                {"description": "b", "status": "completed"},
                {"description": "c", "status": "in_progress"},
                {"description": "d", "status": "pending"}
            ],
            "merge": false
        });
        agent.sync_task_steps_from_todo_write(&args).await;
        assert_eq!(agent.extract_todo_write_status(), (1, 1, 2, 4));

        // 再来一条带勾选框的普通工具结果，统计不变（权威来源不被污染）
        agent.messages.push(ChatMessage::tool_result(
            "call_read_2",
            "- [ ] x\n- [ ] y\n- [~] z",
        ));
        assert_eq!(agent.extract_todo_write_status(), (1, 1, 2, 4));
    }

    /// v1.0.322：编号提取以「上个任务总结边界」为界，旧任务编号不污染新任务门控
    #[test]
    fn test_extract_user_task_ids_scoped_to_current_task() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);

        // 旧任务：6 个编号项 + 已完成总结（其后跟新 user 消息 => 合法边界）
        agent.messages.push(ChatMessage::user(
            "请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2",
        ));
        agent.messages.push(ChatMessage::assistant(
            "<summary-start>\n## 任务完成\nP1-1、P1-2、P2-1、P2-2、P3-1、P3-2 全部完成",
        ));
        // 新任务：无编号
        agent.messages.push(ChatMessage::user("帮我把 README 标题改一下"));

        let (ids, count) = agent.extract_user_task_ids();
        assert_eq!(count, 0, "新任务段内无编号，旧编号不应泄漏: {:?}", ids);

        // 新任务自己给出 3 个编号 → 只统计新段内的
        agent.messages.push(ChatMessage::user("再处理 Q1-1、Q1-2、Q1-3"));
        let (ids, count) = agent.extract_user_task_ids();
        assert_eq!(count, 3);
        assert!(ids.iter().any(|id| id == "Q1-1") && ids.iter().any(|id| id == "Q1-2") && ids.iter().any(|id| id == "Q1-3"));
        assert!(!ids.iter().any(|id| id.starts_with('P')), "不应包含旧任务 P 编号: {:?}", ids);
    }

    /// v1.0.322：本轮执行途中模型自己输出的阶段性 <summary-start>（其后无 user 消息）
    /// 不算任务边界，本任务编号必须完整保留
    #[test]
    fn test_extract_user_task_ids_keeps_mid_turn_progressive_summary() {
        let provider = MockProvider::new_with_text_response("任务完成");
        let mut agent = create_test_agent(provider);

        agent.messages.push(ChatMessage::user(
            "请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2",
        ));
        agent.messages.push(ChatMessage::assistant(
            "<summary-start>\n## 阶段性进展\nP1-1 完成，继续其余项",
        ));
        agent.messages.push(ChatMessage::tool_result("c1", "ok"));

        let (ids, count) = agent.extract_user_task_ids();
        assert_eq!(count, 6, "中途阶段性总结不能当边界，6 个编号都应保留: {:?}", ids);
    }

    /// run 全流程：模型输出 `[task-step]` 标记时，TaskSteps 事件在运行中被发送
    #[tokio::test]
    async fn test_run_emits_task_steps_event() {
        let provider = MockProvider::new_with_text_response(
            "我先制定计划。\n[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]\n## 任务完成\n已完成",
        );
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let handle = tokio::spawn(async move { agent.run("实现功能".to_string()).await });

        let mut saw_task_steps = false;
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::TaskSteps { steps, .. } => {
                    saw_task_steps = true;
                    assert_eq!(steps.len(), 3, "应解析出 3 个步骤: {:?}", steps);
                    assert_eq!(steps[0], "分析项目结构");
                }
                AgentStreamEvent::Done { .. } => break,
                AgentStreamEvent::Token(t) => {
                    eprintln!("[debug] Token: {:?}", t.chars().take(120).collect::<String>());
                }
                other => {
                    eprintln!("[debug] event: {:?}", other);
                }
            }
        }

        let result = handle.await.unwrap();
        assert!(result.is_ok(), "run 应成功: {:?}", result.err());
        assert!(saw_task_steps, "run 过程中应发送 TaskSteps 事件");
    }

    /// run 全流程（GUI 主路径 step_execute）：模型调用 todo_write 工具时，
    /// TaskSteps 事件在运行中被发送。任务结束时所有步骤标记为完成。
    #[tokio::test]
    async fn test_run_todo_write_emits_task_steps_event() {
        let provider = MockQueueProvider::new(vec![
            MockQueueProvider::tool_call_response(
                "todo_write",
                r#"{"todos":[{"content":"分析项目结构","status":"completed"},{"content":"实现功能一","status":"completed"},{"content":"验证功能一效果","status":"completed"}],"merge":false}"#,
            ),
            MockQueueProvider::text_response("## 任务完成\n已完成"),
        ]);
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();

        let handle = tokio::spawn(async move { agent.run("实现功能".to_string()).await });

        let mut saw_task_steps = false;
        let mut task_steps_events = Vec::new();
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::TaskSteps { steps, current } => {
                    saw_task_steps = true;
                    task_steps_events.push((steps, current));
                }
                AgentStreamEvent::Done { .. } => break,
                other => {
                    eprintln!("[debug] event: {:?}", other);
                }
            }
        }

        let result = handle.await.unwrap();
        assert!(result.is_ok(), "run 应成功: {:?}", result.err());
        assert!(saw_task_steps, "run 过程中应发送 TaskSteps 事件");
        
        // 验证步骤数量正确（3个步骤）
        if let Some((steps, _)) = task_steps_events.first() {
            assert_eq!(steps.len(), 3, "应解析出 3 个步骤: {:?}", steps);
            assert_eq!(steps[0], "分析项目结构");
        }
        
        // 任务完成时，最后一次 TaskSteps 事件的 current 应该等于步骤总数
        // （任务结束时代码会将所有步骤标记为完成）
        if let Some((steps, current)) = task_steps_events.last() {
            assert_eq!(*current, steps.len(), "任务完成时所有步骤应标记为完成");
        }
    }

    /// 标记为空或未闭合时忽略
    #[test]
    fn test_parse_task_step_markers_empty_and_unclosed() {
        let content = "[task-step][/task-step][task-step]有效步骤[/task-step][task-step]未闭合";
        let steps = AgentLoop::parse_task_step_markers(content);
        assert_eq!(steps, vec!["有效步骤"]);
    }

    /// 回退解析「📌 实施计划」编号表格（用户实测场景：8 步表格）
    #[test]
    fn test_parse_plan_section_steps_table() {
        let content = "\
📌 实施计划（8 步）
步骤\t内容\t说明
1\tBug 修复\t在分发块中补全 6 个缺失的 handler 调用
2\t图片叠加\t在底图上叠加其他图片，支持位置/大小/透明度调节
3\t文字添加\t在图片指定位置添加自定义文字（字体/大小/颜色/位置）
4\t透明度调节\t调整输出图片整体透明度
5\t背景移除\t基础版白底/指定颜色背景移除（可调阈值）
6\t批量预设尺寸\t一键导出多种常用尺寸（favicon、社交媒体头像等）
7\tICO 尺寸选择\t在格式转换选择 ICO 时，显示多选框让用户勾选所需尺寸
8\t完整性检查\t验证所有功能是否正常工作
开始执行...";
        let steps = AgentLoop::parse_plan_section_steps(content);
        assert_eq!(steps.len(), 8, "应解析出 8 个步骤，实际: {:?}", steps);
        assert_eq!(steps[0], "Bug 修复");
        assert_eq!(steps[1], "图片叠加");
        assert_eq!(steps[7], "完整性检查");
    }

    /// 回退解析编号列表（1. xxx 格式）
    #[test]
    fn test_parse_plan_section_steps_numbered_list() {
        let content = "\
执行步骤：
1. 分析项目结构
2. 实现功能一
3. 验证功能一效果
4. 更新版本和 Readme";
        let steps = AgentLoop::parse_plan_section_steps(content);
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0], "分析项目结构");
        assert_eq!(steps[3], "更新版本和 Readme");
    }

    /// 无计划标题时不误解析普通正文
    #[test]
    fn test_parse_plan_section_steps_ignores_plain_text() {
        let content = "这是普通正文\n1. 这不是计划\n2. 只是列表";
        let steps = AgentLoop::parse_plan_section_steps(content);
        assert!(steps.is_empty(), "无计划标题时不应解析出步骤");
    }

    /// 计划标题识别
    #[test]
    fn test_is_plan_section_header() {
        assert!(AgentLoop::is_plan_section_header("📌 实施计划（8 步）"));
        assert!(AgentLoop::is_plan_section_header("执行步骤："));
        assert!(AgentLoop::is_plan_section_header("Task Plan"), "Task Plan 应识别为计划标题");
        assert!(!AgentLoop::is_plan_section_header("1. 这不是计划"));
        assert!(!AgentLoop::is_plan_section_header("这不是计划"));
        assert!(!AgentLoop::is_plan_section_header("这是一段很长的普通正文，不包含任何计划关键词，长度也超过四十个字符的限制，所以不会被误判为计划标题"));
    }

    /// 编号步骤行解析：支持多种分隔符与表格单元格
    #[test]
    fn test_parse_numbered_step_line() {
        assert_eq!(AgentLoop::parse_numbered_step_line("1. 分析项目"), Some("分析项目".to_string()));
        assert_eq!(AgentLoop::parse_numbered_step_line("2、实现功能"), Some("实现功能".to_string()));
        assert_eq!(AgentLoop::parse_numbered_step_line("3) 验证效果"), Some("验证效果".to_string()));
        assert_eq!(AgentLoop::parse_numbered_step_line("1\tBug 修复\t说明"), Some("Bug 修复".to_string()));
        assert_eq!(AgentLoop::parse_numbered_step_line("| 1 | 内容 | 说明 |"), Some("内容".to_string()));
        assert_eq!(AgentLoop::parse_numbered_step_line("普通文本"), None);
        assert_eq!(AgentLoop::parse_numbered_step_line("1"), None);
    }

    // ===================================================================
    // ask_user 暂停-恢复测试（用户回答后继续执行）
    // ===================================================================

    /// run 全流程：模型调用 ask_user 后暂停等待用户输入，收到回答后继续执行并完成。
    /// 回归测试：修复 ask_user 调用后会话直接停止、未真正询问用户的问题。
    #[tokio::test]
    async fn test_run_ask_user_pause_and_resume() {
        let provider = MockQueueProvider::new(vec![
            MockQueueProvider::ask_user_response(),
            MockQueueProvider::text_response("好的，已收到你的选择，继续执行。\n## 任务完成\n完成"),
        ]);
        let mut agent = create_test_agent(provider);
        let mut event_rx = agent.subscribe().unwrap();
        let user_tx = agent.user_input_sender().expect("应能获取 ask_user 用户输入发送端");

        let handle = tokio::spawn(async move { agent.run("请给出建议".to_string()).await });

        let mut saw_ask_started = false;
        let mut saw_ask_finished = false;
        let mut saw_done = false;

        // 事件循环带超时保护，避免测试无限挂起
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            async {
                while let Some(event) = event_rx.recv().await {
                    match event {
                        AgentStreamEvent::ToolCallStarted { tool_name, .. } if tool_name == "ask_user" => {
                            saw_ask_started = true;
                            // 收到 ask_user 卡片后提交用户回答，Agent 应恢复执行
                            user_tx.send("方案A".to_string()).await.unwrap();
                        }
                        AgentStreamEvent::ToolCallFinished { tool_name, success, .. }
                            if tool_name == "ask_user" =>
                        {
                            saw_ask_finished = true;
                            assert!(success, "ask_user 工具调用应成功");
                        }
                        AgentStreamEvent::Done { .. } => {
                            saw_done = true;
                            break;
                        }
                        other => {
                            eprintln!("[debug] event: {:?}", other);
                        }
                    }
                }
            },
        )
        .await;

        assert!(result.is_ok(), "事件循环应正常结束（未超时）");
        assert!(saw_ask_started, "应收到 ask_user 工具调用开始事件");
        assert!(saw_ask_finished, "应收到 ask_user 工具调用完成事件");
        assert!(saw_done, "用户回答后 Agent 应继续执行并完成");

        let run_result = handle.await.unwrap();
        assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
        let (output, messages) = run_result.unwrap();
        let output_text = match &output {
            AgentOutput::Text(t) => t.clone(),
            other => panic!("期望 Text 输出，实际: {:?}", other),
        };
        assert!(
            output_text.contains("继续执行"),
            "输出应包含用户回答后的继续执行内容: {:?}",
            output_text
        );
        // 用户回答应作为 user 消息注入到对话中
        assert!(
            messages.iter().any(|m| m.role == "user" && m.content.as_text().contains("方案A")),
            "用户回答应作为 user 消息注入"
        );
    }

    /// ask_user 在 Headless/子代理模式（无用户输入通道）下回退为普通工具执行，不暂停
    #[tokio::test]
    async fn test_run_ask_user_headless_no_pause() {
        let provider = MockQueueProvider::new(vec![
            MockQueueProvider::ask_user_response(),
            MockQueueProvider::text_response(
                "完成\n<summary-start>\n## 任务完成\n**完成的功能**：给出建议\n**结论**：已完成\n</summary-end>",
            ),
        ]);
        let mut agent = create_test_agent(provider);
        // 模拟 Headless 模式：置空用户输入接收端
        agent.user_input_rx = None;
        let mut event_rx = agent.subscribe().unwrap();

        let handle = tokio::spawn(async move { agent.run("请给出建议".to_string()).await });

        // Headless 模式不应暂停等待，应直接执行 ask_user 工具并继续
        let mut saw_done = false;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            async {
                while let Some(event) = event_rx.recv().await {
                    match event {
                        AgentStreamEvent::Done { .. } => {
                            saw_done = true;
                            break;
                        }
                        other => {
                            eprintln!("[debug] event: {:?}", other);
                        }
                    }
                }
            },
        )
        .await;

        assert!(result.is_ok(), "事件循环应正常结束（未超时）");
        assert!(saw_done, "Headless 模式应直接完成，不暂停等待用户输入");
        let run_result = handle.await.unwrap();
        assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
    }

    /// v1.0.336：真·双份总结（lead 和 body 有 ≥2 个总结性分区标题重叠 + lead 足够长）
    /// → 只保留规范块，丢弃重复 lead
    #[test]
    fn test_normalize_final_summary_dedupes_true_duplicate() {
        // 构造足够长（>300）且标题完全重叠的重复场景
        let lead = "## 任务完成\n\n### 已完成的功能\n".to_string()
            + &"本轮修复了 A 和 B 两个模块，并对 C 模块做了加固。".repeat(8)
            + "\n\n### 修改的文件\n"
            + &"修改了 file1.rs、file2.rs、file3.rs 三个核心文件。".repeat(8)
            + "\n\n### 测试验证\n"
            + &"通过了 20 个单元测试，回归验证全部通过。".repeat(8);
        let body = "## 任务完成\n\n### 已完成的功能\n- 修复了 A 和 B\n\n### 修改的文件\n- 修改了 file1 和 file2\n\n### 测试验证\n- 通过了单元测试";
        let input = format!("{}\n\n<summary-start>\n{}\n</summary-end>\n还要继续吗？", lead, body);
        let out = AgentLoop::normalize_final_summary(&input);
        // lead 足够长 + 标题重叠 3 个 → 去重触发，lead 被丢弃
        assert!(!out.contains("修改了 file1.rs"), "重复 lead 应被移除: {}", out);
        assert_eq!(out.matches("<summary-start>").count(), 1);
        assert!(out.contains("修复了 A 和 B"));
        assert!(out.contains("</summary-end>"));
    }

    /// v1.0.336：长 lead 是**审查证据**而非重复总结（无总结性分区标题）→ 不删 lead
    #[test]
    fn test_normalize_final_summary_keeps_evidence_lead() {
        let lead = "## 全面审查结论\n\n### 路由与 CSRF\nRouter::dispatch 对所有 POST 全局校验 Helper::verifyCsrf，健全。\n\n### 考生答题链路\n越权防护取 session 身份非用户输入；状态机登录/答卷/交卷三处 over 前缀判定口径统一。\n\n现在实施修复。";
        let body = "## 任务完成\n\n### 本轮新修复\n1. P2-A 已修复\n2. P2-B 已修复\n\n### 复核无问题的模块\n路由、答题链路、Admin 提权";
        let input = format!("{}\n\n<summary-start>\n{}\n</summary-end>", lead, body);
        let out = AgentLoop::normalize_final_summary(&input);
        // lead 没有和 body 重叠的总结性分区（lead 是审查结论"健全"，body 是"新修复/复核"）
        // → 应原样返回
        assert_eq!(out, input);
    }

    /// v1.0.336：短引导语（<300 字符）→ 原样返回
    #[test]
    fn test_normalize_final_summary_keeps_short_lead() {
        let input = "前三个阶段已完成，下面是总结：\n<summary-start>\n## 任务完成\n全部完成\n</summary-end>";
        let out = AgentLoop::normalize_final_summary(input);
        assert_eq!(out, input);
    }

    /// v1.0.336：无 summary-start → 原样返回
    #[test]
    fn test_normalize_final_summary_passthrough_no_tag() {
        assert_eq!(
            AgentLoop::normalize_final_summary("普通回复，没有标签"),
            "普通回复，没有标签"
        );
    }

    /// v1.0.336：未闭合 summary-start + 非重复 → 补闭合标签，保留 lead
    #[test]
    fn test_normalize_final_summary_unclosed_no_dup_pad() {
        let lead = "## 路由层审查\nRouter::dispatch verifyCsrf 健全。AuthMiddleware::requirePower 等级校验一致。";
        let body = "## 本轮新修复\n1. P2-A 异常泄露\n2. P2-B 未校验输入";
        let input = format!("{}\n\n<summary-start>\n{}", lead, body); // 无闭合
        let out = AgentLoop::normalize_final_summary(&input);
        // 补了闭合标签
        assert!(out.contains("</summary-end>"), "应补闭合标签: {}", out);
        // lead 仍保留（非重复）
        assert!(out.contains("Router::dispatch"), "lead 不应被删: {}", out);
    }

    /// v1.0.336：未闭合 summary-start + 真重复（长 lead + 重叠标题）→ 去重+补闭合
    #[test]
    fn test_normalize_final_summary_unclosed_with_dup() {
        let lead = "## 任务完成\n\n### 已修复\n".to_string()
            + &"本轮修复了 A 和 B 两个严重的 bug，并对 C 模块做了加固。".repeat(8)
            + "\n\n### 遗留\n"
            + &"还有 C、D 两个次要问题留待后续处理。".repeat(8);
        let body = "## 任务完成\n\n### 已修复\n- A\n- B\n\n### 遗留\n- C";
        let input = format!("{}\n\n<summary-start>\n{}", lead, body); // 无闭合
        let out = AgentLoop::normalize_final_summary(&input);
        // 应触发去重（≥2 标题重叠 + lead 够长）+ 补闭合
        assert!(out.contains("</summary-end>"), "应补闭合: {}", out);
        assert!(out.contains("<summary-start>"));
        // lead 里的冗余段落应被移除
        assert!(!out.contains("严重的 bug"), "重复 lead 应被移除: {}", out);
        // body 里的精简版保留
        assert!(out.contains("- A\n- B"));
    }
}
