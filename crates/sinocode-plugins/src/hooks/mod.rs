// =============================================================================
// SinoCode Plugins - Hooks 系统
// =============================================================================
// Hooks 在 Agent 操作前后强制插入自定义逻辑。
// 参考 Hook 架构，支持 25 个生命周期事件和 3 种 Hook 类型。
// =============================================================================

use crate::error::PluginResult;
use crate::sdk;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{debug, info, warn};

// =============================================================================
// Hook LLM 提供者 trait
// =============================================================================

/// Hook LLM 提供者 trait
///
/// 为 Prompt Hook 提供轻量级 LLM 判断能力，替代简单的关键词匹配。
/// 由上层（sinocode-core 或应用层）通过适配器实现，
/// 通过依赖倒置避免 sinocode-plugins 对 sinocode-models 的直接依赖。
///
/// 当 LLM 判断失败时，Hook 系统会回退到关键词匹配。
#[async_trait::async_trait]
// async_trait 展开后返回 `Pin<Box<dyn Future>>`，该类型本身就是 must_use，而源码里并没有可删的
// `#[must_use]`——只能放行。
#[allow(clippy::double_must_use)]
pub trait HookLlmProvider: Send + Sync {
    /// 发送判断请求并获取响应
    ///
    /// # 参数
    /// - `system_prompt`: 系统提示词（定义判断规则和输出格式）
    /// - `user_prompt`: 用户提示词（包含待判断的上下文）
    ///
    /// # 返回
    /// LLM 的文本响应（期望为 "YES" 或 "NO"）
    async fn judge(&self, system_prompt: &str, user_prompt: &str) -> Result<String, String>;
}

/// Hook 生命周期事件（参考 25 个事件）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "PascalCase")]
pub enum HookEvent {
    // === 工具生命周期 ===
    /// 工具执行前（可阻止）
    PreToolUse,
    /// 工具执行后
    PostToolUse,
    /// 工具执行失败后（独立于 PostToolUse，用于失败时的自愈/记录）
    PostToolUseFailure,
    /// 工具结果落地前（可链式改写结果；对标 Pi `tool_result`）
    ///
    /// 与 `PostToolUse` 的区别：后者是只读 Observer、结果已落地；
    /// 本事件在 `finalize_tool_call` 的串/并行共用路径上、结果写入
    /// 会话消息/审计/事件总线**之前**触发，handler 可返回局部 patch。
    /// 多个 handler 按扩展 → command hook 注册顺序链式执行，后一个
    /// 看到前一个改写后的结果（Pi middleware 语义）。
    ToolResult,

    // === provider 请求/响应观测（只读 Observer）===
    /// provider 请求发出前（只读）
    ///
    /// 对标 Pi `before_provider_request` 的**观测面**，但刻意不下放改写能力：
    /// 本项目 `ModelProvider` 在 core 层不暴露 HTTP headers / status，且开放
    /// header 改写会让插件篡改鉴权头，削弱沙箱与审计。载荷见
    /// [`HookContext::provider_observation`]；派发结果一律丢弃，不参与 proceed。
    ProviderRequest,
    /// provider 响应返回后、流被消费前（只读）
    ///
    /// 流式路径在 `chat_stream` 返回 `Ok(stream)` 时触发（与 Pi
    /// `after_provider_response` 同一时点），失败/非流式路径在对应分支触发。
    ProviderResponse,

    // === 对话生命周期 ===
    /// 用户提交提示词前（可修改）
    UserPromptSubmit,
    /// P0-1：每轮 LLM 请求发送前（可改写本轮请求：消息/参数/系统提示）
    ///
    ///。默认模式 Gate（插件可拦截/改写请求构建）。
    PrepareRequest,
    /// 已完成一轮 assistant/工具结果后，准备继续推理（可改写下一轮状态）。
    PrepareNextTurn,
    /// 模型响应完成后
    Stop,
    /// P0-1：轮次收尾（每轮完成后触发，携带轮次统计）
    ///
    ///。默认模式 Observer（统计收集/后处理，不阻塞）。
    FinishTurn,

    // === 会话生命周期 ===
    /// 会话开始/恢复/压缩后
    SessionStart,
    /// 会话停止
    #[serde(alias = "SessionEnd")]
    SessionStop,
    /// 通知发生时
    Notification,

    // === 子代理生命周期 ===
    /// 子代理启动前
    SubagentStart,
    /// 子代理完成后
    SubagentStop,

    // === 任务生命周期 ===
    /// 任务完成时
    TaskCompleted,

    // === 上下文生命周期 ===
    /// 上下文压缩前
    PreCompact,
    /// 上下文压缩成功后（生态对齐：Claude Code 的 PostCompact）
    PostCompact,

    // === 检查点生命周期 ===
    /// 检查点创建前
    PreCheckpoint,
    /// 检查点回滚后
    PostRewind,

    // === 审批生命周期 ===
    /// 弹出权限审批等待用户回答时（生态对齐：Claude Code 的 PermissionRequest）
    PermissionRequest,
    /// 用户拒绝审批时（生态对齐：Claude Code 的 PermissionDenied）
    PermissionDenied,
}

/// Hook 类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HookType {
    /// 命令 Hook - 执行 shell 命令
    /// stdin 接收 JSON 上下文，stdout 返回结果
    Command,
    /// 提示 Hook - 使用 LLM 判断 yes/no
    Prompt,
    /// 代理 Hook - 启动多轮子代理验证
    Agent,
}

/// Hook 模式（Observer/Gate 显式分层）
///
/// 区分两类 Hook 的执行语义：
/// - `Observer`：非阻塞事件通知（fire-and-forget），不参与 proceed 判定，
///   失败仅记日志。适用于 PostToolUse、SessionStart、Stop 等通知场景。
/// - `Gate`：阻塞审批，可拒绝操作（proceed=false），必须同步等待结果。
///   适用于 PreToolUse、UserPromptSubmit、PreCompact 等准入场景。
///
/// 与 `async_run` 字段的关系：
/// - `async_run == true` 等价于 `mode == Observer`
/// - `async_run == false`（默认）等价于 `mode == Gate`
/// - 显式设置 `mode` 字段时优先使用 `mode`，向后兼容 `async_run`
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HookMode {
    /// 阻塞审批 Gate：同步等待，可拒绝操作
    Gate,
    /// 非阻塞观察者 Observer：fire-and-forget，不参与 proceed 判定
    Observer,
}

impl HookMode {
    /// 是否为阻塞审批模式
    pub fn is_gate(self) -> bool {
        matches!(self, HookMode::Gate)
    }

    /// 是否为非阻塞观察者模式
    pub fn is_observer(self) -> bool {
        matches!(self, HookMode::Observer)
    }
}

/// Gate 类 Hook 的默认超时（秒）
///
/// 阻塞审批应快速返回
/// 避免拖慢 agent 主循环。30 秒足够覆盖大多数 lint/format/test 命令。
pub const GATE_DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Observer 类 Hook 的默认超时（秒）
///
/// 观察者 hook 可执行较重的
/// 异步任务（如通知、统计上报），给予 60 秒宽松超时。
pub const OBSERVER_DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Hook 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hook {
    /// Hook 名称
    pub name: String,
    /// 事件类型
    pub event: HookEvent,
    /// Hook 类型
    pub hook_type: HookType,
    /// 命令（Command 类型）
    pub command: Option<String>,
    /// 提示词（Prompt 类型）
    pub prompt: Option<String>,
    /// 代理配置（Agent 类型）
    pub agent_config: Option<AgentHookConfig>,
    /// 工具名匹配器（可选，只匹配特定工具）
    pub matcher: Option<String>,
    /// 工具参数条件（Claude Code `if` 字段，如 `Bash(git push *)`）
    ///
    /// 仅对携带工具参数的 PostToolUse 生效；无参数时视为满足条件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_condition: Option<String>,
    /// 是否启用
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 状态消息（兼容旧格式）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    /// 超时时间（秒，仅 Command 类型，默认 30）
    #[serde(default)]
    pub timeout: Option<u64>,
    /// 是否异步执行（fire-and-forget，不阻塞主流程，不参与 proceed 判定）
    ///
    /// `alias = "async"`：兼容 Claude Code hooks.json 的字段名。
    #[serde(default, alias = "async")]
    pub async_run: bool,
    /// 显式 Hook 模式（Observer/Gate 分层）
    ///
    /// - `Some(HookMode::Observer)` 等价于 `async_run = true`
    /// - `Some(HookMode::Gate)` 等价于 `async_run = false`
    /// - `None`（默认）：从 `async_run` 字段推导模式（向后兼容）
    ///
    /// 推荐新配置显式设置此字段，避免 `async_run` 的语义歧义。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<HookMode>,
}

fn default_true() -> bool {
    true
}

/// 代理 Hook 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHookConfig {
    /// 最大迭代次数
    pub max_iterations: usize,
    /// 系统提示词
    pub system_prompt: String,
    /// 只读模式
    #[serde(default)]
    pub read_only: bool,
}

impl Hook {
    /// 身份键：`event|matcher|name|if_condition`。
    ///
    /// 注册入口（`HookManager::register`）与资源解析层（`compat.rs`）判定
    /// 「同一个 hook」的同一把尺子——hooks.json、settings.json、插件包
    /// 三条来源共用，键不一致就会出现「解析层认为重复、注册层照单全收」
    /// 的双执行。不能只用 name：嵌套格式里 name 直接取命令字符串，
    /// 同一脚本挂两个事件、或同事件配两个 matcher，都是合法的不同 hook。
    /// `if_condition` 同理：同命令同 matcher 但 `if` 不同的两条是不同 hook，
    /// 键漏掉 `if` 会让后一条在解析层被静默丢弃（条件永远不生效）。
    pub fn identity_key(&self) -> String {
        format!(
            "{:?}|{}|{}|{}",
            self.event,
            self.matcher.as_deref().unwrap_or("*"),
            self.name,
            self.if_condition.as_deref().unwrap_or("")
        )
    }

    /// 解析当前 Hook 的有效模式
    ///
    /// 优先级：
    /// 1. 显式 `mode` 字段（`Some(HookMode::...)`）
    /// 2. 回退到 `async_run` 字段（`true` → Observer，`false` → Gate）
    ///
    /// 这样既支持新配置显式声明模式，又向后兼容旧配置的 `async_run` 字段。
    pub fn effective_mode(&self) -> HookMode {
        if let Some(mode) = self.mode {
            return mode;
        }
        if self.async_run {
            HookMode::Observer
        } else {
            HookMode::Gate
        }
    }

    /// 解析当前 Hook 的有效超时（秒）
    ///
    /// 优先级：
    /// 1. 显式 `timeout` 字段
    /// 2. 按 `effective_mode()` 返回默认值：
    ///    - Gate → `GATE_DEFAULT_TIMEOUT_SECS`（30 秒）
    ///    - Observer → `OBSERVER_DEFAULT_TIMEOUT_SECS`（60 秒）
    pub fn effective_timeout_secs(&self) -> u64 {
        if let Some(t) = self.timeout {
            return t;
        }
        match self.effective_mode() {
            HookMode::Gate => GATE_DEFAULT_TIMEOUT_SECS,
            HookMode::Observer => OBSERVER_DEFAULT_TIMEOUT_SECS,
        }
    }

    /// 是否为阻塞审批模式（便捷方法）
    pub fn is_gate(&self) -> bool {
        self.effective_mode().is_gate()
    }

    /// 是否为非阻塞观察者模式（便捷方法）
    pub fn is_observer(&self) -> bool {
        self.effective_mode().is_observer()
    }
}

/// 事件默认模式分类
///
/// 根据事件的语义推荐默认模式：
/// - 准入/审批类事件（Pre*）默认 Gate
/// - 通知/后置类事件（Post*、Stop、SessionStart 等）默认 Observer
///
/// 此函数仅用于"未显式声明 mode 且 async_run 为 false"时的默认推荐，
/// 实际执行仍以 [`Hook::effective_mode`] 为准。
impl HookEvent {
    pub fn default_mode(&self) -> HookMode {
        match self {
            // 准入审批类：默认 Gate
            HookEvent::PreToolUse
            | HookEvent::UserPromptSubmit
            | HookEvent::PreCompact
            | HookEvent::PreCheckpoint
            | HookEvent::SubagentStart
            | HookEvent::PrepareRequest
            | HookEvent::PrepareNextTurn => HookMode::Gate,

            // 通知/后置类：默认 Observer
            HookEvent::PostToolUse
            | HookEvent::PostToolUseFailure
            | HookEvent::ToolResult
            | HookEvent::Stop
            | HookEvent::SessionStart
            | HookEvent::SessionStop
            | HookEvent::Notification
            | HookEvent::SubagentStop
            | HookEvent::TaskCompleted
            | HookEvent::PostRewind
            | HookEvent::PostCompact
            | HookEvent::PermissionRequest
            | HookEvent::PermissionDenied
            | HookEvent::FinishTurn
            | HookEvent::ProviderRequest
            | HookEvent::ProviderResponse => HookMode::Observer,
        }
    }

    /// 是否为**只读观测事件**：结果一律不回传宿主，不得参与 proceed / 改写判定。
    ///
    /// 这是 SDK 净化与 `HookManager::observe` 的共同权威源，新增只读事件时
    /// 只需在此登记一处，避免「文档说只读、实现却能 deny」的双源漂移。
    pub fn is_read_only_observer(&self) -> bool {
        matches!(
            self,
            HookEvent::ProviderRequest | HookEvent::ProviderResponse
        )
    }
}

/// Hook 执行上下文
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookContext {
    /// 事件类型
    pub event: HookEvent,
    /// 工具名（如果是工具相关事件）
    pub tool_name: Option<String>,
    /// 工具参数
    pub tool_args: Option<serde_json::Value>,
    /// 工具结果（PostToolUse 事件）
    pub tool_result: Option<serde_json::Value>,
    /// 用户输入（UserPromptSubmit 事件）
    pub user_input: Option<String>,
    /// 会话 ID
    pub session_id: Option<String>,
    /// 文件路径
    pub file_path: Option<String>,
    /// P0-1：当前轮次号（PrepareRequest / FinishTurn 事件）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_iteration: Option<u32>,
    /// P0-1：轮次统计（FinishTurn 事件，携带本轮 token/工具调用等统计）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_stats: Option<serde_json::Value>,
    /// provider 级观测载荷（ProviderRequest / ProviderResponse 事件）
    ///
    /// 只含**元数据**（模型、传输方式、消息/工具计数、耗时、成功与否等），
    /// 刻意不含消息正文、工具参数与 HTTP headers——既避免每轮序列化数十 KB
    /// 上下文，也不把 API key 之类的传输层凭据暴露给插件。字段表见
    /// `docs/sdk.md` §4。None 时不出现在 command hook 的 stdin JSON 里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_observation: Option<serde_json::Value>,
}

impl HookContext {
    /// 创建新的 Hook 执行上下文
    pub fn new(event: HookEvent) -> Self {
        Self {
            event,
            tool_name: None,
            tool_args: None,
            tool_result: None,
            user_input: None,
            session_id: None,
            file_path: None,
            turn_iteration: None,
            turn_stats: None,
            provider_observation: None,
        }
    }

    /// 设置轮次号（P0-1 PrepareRequest / FinishTurn）
    pub fn with_turn_iteration(mut self, iteration: u32) -> Self {
        self.turn_iteration = Some(iteration);
        self
    }

    /// 设置轮次统计（P0-1 FinishTurn）
    pub fn with_turn_stats(mut self, stats: serde_json::Value) -> Self {
        self.turn_stats = Some(stats);
        self
    }

    /// 设置 provider 观测载荷（ProviderRequest / ProviderResponse）
    pub fn with_provider_observation(mut self, observation: serde_json::Value) -> Self {
        self.provider_observation = Some(observation);
        self
    }

    /// 设置工具名
    pub fn with_tool_name(mut self, name: impl Into<String>) -> Self {
        self.tool_name = Some(name.into());
        self
    }

    /// 设置工具参数
    pub fn with_tool_args(mut self, args: serde_json::Value) -> Self {
        self.tool_args = Some(args);
        self
    }

    /// 设置文件路径
    pub fn with_file_path(mut self, path: impl Into<String>) -> Self {
        self.file_path = Some(path.into());
        self
    }

    /// 设置会话 ID
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }

    /// 设置用户输入
    pub fn with_user_input(mut self, input: impl Into<String>) -> Self {
        self.user_input = Some(input.into());
        self
    }

    /// 设置工具结果（PostToolUse / PostToolUseFailure）
    pub fn with_tool_result(mut self, result: serde_json::Value) -> Self {
        self.tool_result = Some(result);
        self
    }

    /// 可选会话 ID（None 保持不变）
    pub fn with_session_id_opt(mut self, id: Option<&str>) -> Self {
        if let Some(id) = id {
            self.session_id = Some(id.to_string());
        }
        self
    }

    /// 可选用户输入（None 保持不变）
    pub fn with_user_input_opt(mut self, input: Option<&str>) -> Self {
        if let Some(input) = input {
            self.user_input = Some(input.to_string());
        }
        self
    }

    /// 可选轮次号（None 保持不变）
    pub fn with_turn_iteration_opt(mut self, iteration: Option<u32>) -> Self {
        self.turn_iteration = iteration.or(self.turn_iteration);
        self
    }

    /// 序列化为 JSON（传给 Hook 命令的 stdin）
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }
}

/// Hook 执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookResult {
    /// Hook 名称
    pub hook_name: String,
    /// 是否允许操作继续
    pub proceed: bool,
    /// 原因（如果拒绝）
    pub reason: Option<String>,
    /// 修改后的输入（如果 Hook 修改了输入）
    ///
    /// P0-1 PrepareRequest：Command 钩子可通过 stdout 输出 JSON 对象
    /// `{"modified_request": {...}}`（别名 `modified_input` / `updated_request`）
    /// 改写本轮请求参数，支持的键：`model` / `temperature` / `max_tokens` / `system`。
    pub modified_input: Option<serde_json::Value>,
    /// Hook 输出
    pub output: Option<String>,
    /// P0-1：本轮请求的附加动态上下文（PrepareRequest Gate 钩子）
    ///
    /// Command 钩子可通过 stdout 输出 JSON 对象
    /// `{"additional_context": "..."}`（别名 `context`）提供，
    /// 仅注入到**本轮请求**末尾（不写入会话历史、不污染静态缓存段），
    /// 多个钩子的上下文按执行顺序拼接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// 执行时间（毫秒）
    pub duration_ms: u64,
}

/// 工具结果改写白名单（对标 Pi `tool_result` 的 partial patches）
///
/// 只允许改这 4 个字段；`tool_name` / `duration_ms` / `structured_content` /
/// `terminate` 等身份、计时与控制流字段禁止被插件改动，否则插件能伪造工具
/// 身份、绕过终止判定或让审计与模型看到不一致的结果。
pub const TOOL_RESULT_PATCH_KEYS: [&str; 4] = ["content", "error", "is_error", "details"];

/// 把单个 handler 返回的 patch 合并进工具结果视图。
///
/// 视图是 `ToolExecutionResult` 的 JSON 形态，另附一个派生的 `is_error`
/// 便捷键（`= !success`）供 handler 阅读。patch 为局部对象，未提供的字段
/// 保持当前值（Pi middleware 的 omitted-fields-keep-current 语义）。
/// 未知键或类型不符一律静默忽略——钩子输出格式问题不得阻断工具主流程。
///
/// 返回实际生效的键名，供诊断与测试断言。
pub fn apply_tool_result_patch(
    result: &mut serde_json::Value,
    patch: &serde_json::Value,
) -> Vec<&'static str> {
    let Some(patch_map) = patch.as_object() else {
        return Vec::new();
    };
    let Some(obj) = result.as_object_mut() else {
        return Vec::new();
    };
    let mut applied = Vec::new();

    // 白名单以 TOOL_RESULT_PATCH_KEYS 为唯一权威源：新增可改写字段必须同时
    // 登记进常量并在此补分支。若让实现自己硬编码一份清单，改常量不会改变
    // 行为，SDK 文档（§4）声称的「白名单见常量」就会变成第二个失真的源。
    for &key in TOOL_RESULT_PATCH_KEYS.iter() {
        let Some(v) = patch_map.get(key) else {
            continue;
        };
        match key {
            "content" | "error" => {
                if let Some(s) = v.as_str() {
                    obj.insert(key.to_string(), serde_json::Value::String(s.to_string()));
                    applied.push(key);
                }
            }
            "details" => {
                obj.insert(key.to_string(), v.clone());
                applied.push(key);
            }
            "is_error" => {
                if let Some(flag) = v.as_bool() {
                    obj.insert("success".to_string(), serde_json::Value::Bool(!flag));
                    obj.insert("is_error".to_string(), serde_json::Value::Bool(flag));
                    applied.push(key);
                }
            }
            // 常量是编译期固定的 [&str; 4]；此分支只在常量扩展却漏补处理时
            // 命中，静默忽略（钩子输出格式问题不得抛错阻断工具主流程）。
            _ => {}
        }
    }
    applied
}

/// 构造工具结果事件的上下文（结果视图随链式改写更新）
fn tool_result_context(
    event: HookEvent,
    tool_name: &str,
    args: &serde_json::Value,
    result: &serde_json::Value,
) -> HookContext {
    let mut context = HookContext::new(event)
        .with_tool_name(tool_name)
        .with_tool_args(args.clone());
    context.tool_result = Some(result.clone());
    context
}

/// Hook 管理器
pub struct HookManager {
    /// 已注册的 Hook
    hooks: Vec<Hook>,
    /// 设置文件路径
    settings_path: Option<PathBuf>,
    /// 项目根目录（用于执行命令）
    project_root: Option<PathBuf>,
    /// LLM 提供者（用于 Prompt Hook 的智能判断）
    ///
    /// 为 None 时，Prompt Hook 回退到关键词匹配。
    llm_provider: Option<Arc<dyn HookLlmProvider>>,
    /// 进程内一等扩展（§7.8 M1，`sdk` 模块）
    ///
    /// 第三 hook 源：`execute_hooks` 先分发扩展（结果排在子进程 Hook
    /// 之前），拒绝/批处理判定共用同一套规则，SDK 不创造第二种「拒绝」语义。
    extensions: Arc<sdk::ExtensionRegistry>,
}

impl fmt::Debug for HookManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookManager")
            .field("hooks_count", &self.hooks.len())
            .field("extensions_count", &self.extensions.len())
            .field("settings_path", &self.settings_path)
            .field("project_root", &self.project_root)
            .field("has_llm_provider", &self.llm_provider.is_some())
            .finish()
    }
}

impl HookManager {
    /// 创建 Hook 管理器
    pub fn new() -> Self {
        Self {
            hooks: Vec::new(),
            settings_path: None,
            project_root: None,
            llm_provider: None,
            extensions: Arc::new(sdk::ExtensionRegistry::default()),
        }
    }

    /// 注册进程内一等扩展（§7.8 M1）
    ///
    /// 同 id 重复注册返回 false（幂等，装配重跑安全）；注册后扩展的 hook
    /// 在**所有** `execute_hooks` 调用中生效。扩展声明的工具需由装配方在
    /// `ToolRegistry` 建好后调用 [`Self::register_extension_tools`] 接线
    /// （HookManager 不持有 registry，无法在注册时自动完成）。
    pub fn register_extension(&self, extension: Arc<dyn sdk::Extension>) -> bool {
        self.extensions.register(extension)
    }

    /// 把已注册扩展的工具写进 `ToolRegistry`（§7.8 M1 装配步骤）
    ///
    /// 直接委托 [`sdk::ExtensionRegistry::register_tools_into`]。装配方在
    /// `ToolRegistry` 创建后调用一次；重复调用幂等，插件 reload 后可再次
    /// 调用以替换成最新 handler。
    pub fn register_extension_tools(
        &self,
        registry: &sinocode_tools::registry::ToolRegistry,
    ) -> sdk::ExtensionToolWiring {
        self.extensions.register_tools_into(registry)
    }

    /// 扩展注册表（装配方用它批量注册 / 读取状态）
    pub fn extensions(&self) -> &sdk::ExtensionRegistry {
        &self.extensions
    }

    /// 扩展注册表的 `Arc` 句柄
    ///
    /// 给 `PluginRuntime` 缓存用：装配方在同步函数里注册扩展工具时不需要
    /// 持有整个 `HookManager`，也不必在 async 运行时内取 tokio 读锁。
    pub fn extensions_arc(&self) -> std::sync::Arc<sdk::ExtensionRegistry> {
        std::sync::Arc::clone(&self.extensions)
    }

    /// 设置项目根目录
    pub fn set_project_root(&mut self, root: PathBuf) {
        self.project_root = Some(root);
    }

    /// 设置 LLM 提供者（用于 Prompt Hook 的智能判断）
    ///
    /// 设置后，Prompt Hook 将使用 LLM 进行判断；
    /// LLM 调用失败时自动回退到关键词匹配。
    pub fn set_llm_provider(&mut self, provider: Arc<dyn HookLlmProvider>) {
        self.llm_provider = Some(provider);
    }

    /// 从设置文件加载 Hook
    ///
    /// 支持 .sinocode/settings.json 和 .claude/settings.json 中的 hooks 配置
    pub async fn load_from_settings(&mut self, path: &std::path::Path) -> PluginResult<()> {
        if !path.exists() {
            debug!("设置文件不存在: {:?}", path);
            return Ok(());
        }

        let content = tokio::fs::read_to_string(path).await?;
        let settings: serde_json::Value = serde_json::from_str(&content)?;

        // 解析 hooks 字段
        if let Some(hooks_config) = settings.get("hooks") {
            self.parse_hooks_from_settings(hooks_config)?;
        }

        self.settings_path = Some(path.to_path_buf());
        info!("从设置文件加载了 {} 个 Hook", self.hooks.len());
        Ok(())
    }

    /// 从 settings.json 的 hooks 字段解析 Hook
    fn parse_hooks_from_settings(&mut self, hooks_config: &serde_json::Value) -> PluginResult<()> {
        // 格式: { "hooks": { "PreToolUse": [...], "PostToolUse": [...] } }
        if let Some(events) = hooks_config.as_object() {
            for (event_name, hook_list) in events {
                let event = match Self::parse_event_name(event_name) {
                    Some(e) => e,
                    None => {
                        warn!("未知的 Hook 事件类型: {}, 跳过", event_name);
                        continue;
                    }
                };

                if let Some(hooks) = hook_list.as_array() {
                    for hook_value in hooks {
                        match self.parse_single_hook(event.clone(), hook_value) {
                            Ok(hook) => {
                                // 走统一注册入口：settings.json 与 hooks.json、
                                // 两份 settings.json 之间的重复在这里被拦下
                                self.register(hook);
                            }
                            Err(e) => warn!("跳过无效 Hook: {}", e),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 解析事件名称（编译期穷尽棘轮）
    ///
    /// 刻意用**穷尽 match**而不是字符串表：表驱动时新增 `HookEvent` 变体只需
    /// 「在表里加一行」，忘了就静默漏掉——历史上 `PrepareNextTurn` 是这样，
    /// 而 `every_hook_event_round_trips_through_parse_event_name` 的守卫数组
    /// 后来也漏了 `ToolResult` / `PostCompact` 等变体，守卫形同虚设。
    /// match 由编译器强制每个变体都有解析分支，把「枚举里有、解析里没有」
    /// 从「靠测试发现」升级为编译错误。别名单独列在最后。
    pub(crate) fn parse_event_name(name: &str) -> Option<HookEvent> {
        let event = match name {
            "PreToolUse" => HookEvent::PreToolUse,
            "PostToolUse" => HookEvent::PostToolUse,
            "PostToolUseFailure" => HookEvent::PostToolUseFailure,
            "ToolResult" => HookEvent::ToolResult,
            "UserPromptSubmit" => HookEvent::UserPromptSubmit,
            "PrepareRequest" => HookEvent::PrepareRequest,
            "PrepareNextTurn" => HookEvent::PrepareNextTurn,
            "FinishTurn" => HookEvent::FinishTurn,
            "Stop" => HookEvent::Stop,
            "SessionStart" => HookEvent::SessionStart,
            "SessionStop" => HookEvent::SessionStop,
            "Notification" => HookEvent::Notification,
            "SubagentStart" => HookEvent::SubagentStart,
            "SubagentStop" => HookEvent::SubagentStop,
            "TaskCompleted" => HookEvent::TaskCompleted,
            "PreCompact" => HookEvent::PreCompact,
            "PostCompact" => HookEvent::PostCompact,
            "PreCheckpoint" => HookEvent::PreCheckpoint,
            "PostRewind" => HookEvent::PostRewind,
            "PermissionRequest" => HookEvent::PermissionRequest,
            "PermissionDenied" => HookEvent::PermissionDenied,
            "ProviderRequest" => HookEvent::ProviderRequest,
            "ProviderResponse" => HookEvent::ProviderResponse,
            // 生态别名：Claude Code 的 SessionEnd 对应本项目的 SessionStop
            "SessionEnd" => HookEvent::SessionStop,
            _ => return None,
        };
        Some(event)
    }

    /// 解析单个 Hook 配置
    fn parse_single_hook(
        &self,
        event: HookEvent,
        value: &serde_json::Value,
    ) -> Result<Hook, String> {
        let name = value
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unnamed")
            .to_string();

        let hook_type_str = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("command");

        let hook_type = match hook_type_str {
            "command" => HookType::Command,
            "prompt" => HookType::Prompt,
            "agent" => HookType::Agent,
            other => return Err(format!("未知的 Hook 类型: {}", other)),
        };

        let command = value
            .get("command")
            .and_then(|v| v.as_str())
            .map(String::from);
        let prompt = value
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(String::from);
        let matcher = value
            .get("matcher")
            .and_then(|v| v.as_str())
            .map(String::from);
        let enabled = value
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let status_message = value
            .get("status_message")
            .and_then(|v| v.as_str())
            .map(String::from);
        // settings.json 的 hook 同样允许 if/timeout/async，此前硬编码为
        // None/false，导致这些字段被静默忽略。
        let if_condition = value.get("if").and_then(|v| v.as_str()).map(String::from);
        let timeout = value.get("timeout").and_then(|v| v.as_u64());
        let async_run = value
            .get("async_run")
            .or_else(|| value.get("async"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // 解析 agent_config
        let agent_config = value.get("agent_config").map(|ac| AgentHookConfig {
            max_iterations: ac
                .get("max_iterations")
                .and_then(|v| v.as_u64())
                .unwrap_or(5) as usize,
            system_prompt: ac
                .get("system_prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            read_only: ac
                .get("read_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        });

        // 解析显式 mode 字段
        // 接受 "gate" / "observer" 两种值；未指定时为 None，由 effective_mode 推导
        let mode = value.get("mode").and_then(|v| v.as_str()).and_then(|s| {
            match s.to_ascii_lowercase().as_str() {
                "gate" => Some(HookMode::Gate),
                "observer" => Some(HookMode::Observer),
                _ => None,
            }
        });

        Ok(Hook {
            if_condition,
            name,
            event,
            hook_type,
            command,
            prompt,
            agent_config,
            matcher,
            enabled,
            status_message,
            timeout,
            async_run,
            mode,
        })
    }

    /// 注册 Hook——统一注册入口，按身份键（`Hook::identity_key`）查重。
    ///
    /// 返回 `true` 表示新注册；`false` 表示同键已存在、本次被忽略。
    /// 在此之前本函数是纯 push：hooks.json（解析层已去重）与 settings.json
    /// 之间、以及 `.sinocode`/`.claude` 两份 settings.json 之间，同一 hook
    /// 会被注册两次并**双执行**——同一条命令跑两遍，副作用也是两遍。
    pub fn register(&mut self, hook: Hook) -> bool {
        let key = hook.identity_key();
        if self.hooks.iter().any(|h| h.identity_key() == key) {
            debug!(
                "跳过重复 Hook 注册: {} (事件: {:?})——同身份键的 Hook 已注册",
                hook.name, hook.event
            );
            return false;
        }
        info!(
            "注册 Hook: {} (事件: {:?}, 类型: {:?})",
            hook.name, hook.event, hook.hook_type
        );
        self.hooks.push(hook);
        true
    }

    /// 移除 Hook
    pub fn remove(&mut self, name: &str) {
        self.hooks.retain(|h| h.name != name);
    }

    /// 执行指定事件的所有 Hook
    ///
    /// 返回所有 Hook 的执行结果。
    /// 如果任何 Hook 返回 proceed=false，则操作被阻止。
    ///
    /// 递归保护：Hook 命令内若再次调用 sinocode
    /// 通过 `SINOCODE_HOOK_EVENT` 环境变量检测递归，跳过 Hook 执行避免无限循环。
    pub async fn execute_hooks(&self, event: HookEvent, context: &HookContext) -> Vec<HookResult> {
        // 递归保护：如果当前进程是由 Hook 命令启动的子进程，
        // 则跳过 Hook 执行，避免 hook → sinocode → hook 无限递归
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            debug!("检测到 SINOCODE_HOOK_EVENT 环境变量，跳过 Hook 执行（递归保护）");
            return Vec::new();
        }

        let mut results = Vec::new();

        // 进程内一等扩展先分发（§7.8 M1）：结果排在子进程 Hook 之前——
        // 一等扩展可信级最高，且「全跑再判」的批处理语义下先产出扩展的
        // deny reason；子进程 Hook 仍然全部执行（不引入短路变更）。
        // 空表零开销：无扩展时一次判空即返回。
        if !self.extensions.is_empty() {
            let ext_results = self.extensions.dispatch(event.clone(), context).await;
            results.extend(ext_results);
        }

        for hook in &self.hooks {
            // 只处理匹配事件类型的 Hook
            if hook.event != event {
                continue;
            }

            // 跳过禁用的 Hook
            if !hook.enabled {
                continue;
            }

            // 如果 Hook 有 matcher，检查是否匹配
            if let Some(ref matcher) = hook.matcher {
                if let Some(ref tool_name) = context.tool_name {
                    if !self.match_tool_name(matcher, tool_name) {
                        debug!(
                            "Hook '{}' 的 matcher '{}' 不匹配工具 '{}', 跳过",
                            hook.name, matcher, tool_name
                        );
                        continue;
                    }
                } else {
                    // 有 matcher 但上下文没有工具名，跳过
                    continue;
                }
            }

            // Claude Code `if` 条件：按工具名 + 命令文本 glob 过滤
            if let Some(ref condition) = hook.if_condition {
                if !hook_passes_if_condition(condition, context) {
                    debug!(
                        "Hook '{}' 的 if 条件 '{}' 不满足（工具 {:?}），跳过",
                        hook.name, condition, context.tool_name
                    );
                    continue;
                }
            }

            // async hook: fire-and-forget，不阻塞主流程，不参与 proceed 判定
            if hook.is_observer() && hook.hook_type == HookType::Command {
                if let Some(ref command_str) = hook.command {
                    let command_str = command_str.clone();
                    let hook_name = hook.name.clone();
                    // R12-DEEP-004: 不再 unwrap_or_default 吞噬序列化失败。
                    // context 序列化失败时传空 JSON 对象给 hook，hook 仍能执行，
                    // 但记录 warn 便于排查 context 序列化问题。
                    let context_str = match serde_json::to_string(&context.to_json()) {
                        Ok(s) => s,
                        Err(e) => {
                            tracing::warn!(
                                "Hook context 序列化失败 (hook={}): {}，传空对象给 hook",
                                hook_name,
                                e
                            );
                            "{}".to_string()
                        }
                    };
                    let project_root = self.project_root.clone();
                    let timeout_secs = hook.effective_timeout_secs();
                    // R2.3f: 用 spawn + 单独监控 task 检测 panic
                    // tokio::JoinHandle await 返回 Err(JoinError) 表示 panic
                    let handle: tokio::task::JoinHandle<()> = tokio::spawn(async move {
                        let temp_manager = HookManager {
                            hooks: Vec::new(),
                            settings_path: None,
                            project_root,
                            llm_provider: None,
                            extensions: Arc::new(sdk::ExtensionRegistry::default()),
                        };
                        match temp_manager
                            .run_hook_command(&command_str, &context_str, timeout_secs)
                            .await
                        {
                            Ok(_) => tracing::debug!("async hook '{}' 执行完成", hook_name),
                            Err(e) => tracing::warn!("async hook '{}' 执行失败: {}", hook_name, e),
                        }
                    });
                    // spawn 一个监控 task 来 await JoinHandle，检测 panic
                    tokio::spawn(async move {
                        if let Err(join_err) = handle.await {
                            if join_err.is_panic() {
                                tracing::error!("async hook 任务 panic（已恢复）: {}", join_err);
                            } else {
                                tracing::warn!("async hook 任务被取消: {}", join_err);
                            }
                        }
                    });
                    continue;
                }
            }

            let result = self.execute_single_hook(hook, context).await;
            results.push(result);

            // 如果某个 Hook 拒绝了操作，后续 Hook 仍执行，但整体结果为拒绝
        }

        results
    }

    /// 工具结果链式改写（对标 Pi `tool_result` middleware）
    ///
    /// 执行顺序：一等扩展（按注册序）→ 同步 command/prompt/agent hook（按注册序）。
    /// 每个 handler 的 `HookContext.tool_result` 都是**前一个 handler 改写后**
    /// 的结果视图；`HookResult.modified_input` 在本事件下解释为结果 patch，
    /// 经 [`apply_tool_result_patch`] 按白名单合并。`proceed=false` 只记日志、
    /// 不丢弃结果——Observer 语义下不允许钩子抹掉已执行工具的副作用。
    ///
    /// 刻意不复用 `execute_hooks` 的「全跑再判」批处理：批处理只构造一次
    /// context，无法让后一个 handler 看到前一个的改写。这里独立做顺序折叠；
    /// async hook 是 fire-and-forget、拿不到返回值，因此不参与改写。
    pub async fn fold_tool_result(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        mut result: serde_json::Value,
    ) -> serde_json::Value {
        // 与 execute_hooks 一致的递归保护：hook 子进程内不再触发 hook
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            return result;
        }
        // 派生便捷键，让 handler 能用 Pi 风格的 is_error 阅读结果
        if let Some(obj) = result.as_object_mut() {
            let success = obj.get("success").and_then(|v| v.as_bool()).unwrap_or(true);
            obj.insert("is_error".to_string(), serde_json::Value::Bool(!success));
        }

        // 一等扩展优先（panic 隔离见 ExtensionRegistry::dispatch_tool_result_folded）
        self.extensions
            .dispatch_tool_result_folded(tool_name, args, &mut result)
            .await;

        for hook in self
            .hooks
            .iter()
            .filter(|h| h.event == HookEvent::ToolResult && h.enabled && !h.is_observer())
        {
            if let Some(ref matcher) = hook.matcher {
                if !self.match_tool_name(matcher, tool_name) {
                    continue;
                }
            }
            let context = tool_result_context(HookEvent::ToolResult, tool_name, args, &result);
            if let Some(ref condition) = hook.if_condition {
                if !hook_passes_if_condition(condition, &context) {
                    continue;
                }
            }
            let r = self.execute_single_hook(hook, &context).await;
            if !r.proceed {
                debug!(
                    "ToolResult hook '{}' 返回 deny，按 Observer 语义忽略（结果已产生）",
                    r.hook_name
                );
            }
            if let Some(patch) = r.modified_input.as_ref() {
                let applied = apply_tool_result_patch(&mut result, patch);
                if !applied.is_empty() {
                    debug!("ToolResult hook '{}' 改写字段: {:?}", r.hook_name, applied);
                }
            }
        }
        result
    }

    /// 检查是否应该继续（所有 Hook 都允许）
    pub fn should_proceed(&self, results: &[HookResult]) -> bool {
        results_should_proceed(results)
    }

    /// 获取拒绝原因
    pub fn denial_reason<'a>(&self, results: &'a [HookResult]) -> Option<&'a str> {
        results_denial_reason(results)
    }

    /// 列出所有 Hook
    pub fn list_hooks(&self) -> &[Hook] {
        &self.hooks
    }

    /// 清空所有 Hook
    pub fn clear(&mut self) {
        self.hooks.clear();
    }

    /// 按 event 过滤 Hook
    pub fn hooks_for_event(&self, event: &HookEvent) -> Vec<&Hook> {
        self.hooks.iter().filter(|h| &h.event == event).collect()
    }

    /// 热路径预检：是否为指定事件配置了 Hook
    ///
    /// 在热路径（如 PreToolUse 前的每次工具调用）先查"是否配置了 hook"，
    /// 无配置则跳过 payload 构造和 execute_hooks 调用，零开销。
    ///
    /// # 示例
    /// ```ignore
    /// if hm.hook_configured(&HookEvent::PreToolUse) {
    ///     let results = hm.execute_hooks(HookEvent::PreToolUse, &context).await;
    ///     if !hm.should_proceed(&results) { /* 拒绝 */ }
    /// }
    /// ```
    pub fn hook_configured(&self, event: &HookEvent) -> bool {
        // 递归保护：Hook 子进程内永远返回 false
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            return false;
        }
        self.hooks.iter().any(|h| &h.event == event && h.enabled)
    }

    /// 热路径预检：是否有任何能改写 `ToolResult` 的 handler
    ///
    /// 无配置时宿主可跳过「序列化整个工具结果 → 折叠 → 回写」，避免为
    /// 50KB 级工具输出每轮做一次无意义的 JSON 往返。一等扩展即便只实现了
    /// default no-op 也计入（dispatch 本身空表零开销，见 `fold_tool_result`）。
    pub fn tool_result_configured(&self) -> bool {
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            return false;
        }
        self.hooks
            .iter()
            .any(|h| h.event == HookEvent::ToolResult && h.enabled && !h.is_observer())
            || !self.extensions.is_empty()
    }

    /// 派发**只读观测事件**（provider 请求/响应）到全部 hook 源，返回 `()`。
    ///
    /// 只读是类型级保证：没有返回值，宿主无从消费 `proceed` / `modified_input`
    /// / `additional_context`，因此插件无法拒绝推理、改写请求或注入上下文。
    /// 一等扩展侧另有一层净化（见 `ExtensionRegistry::dispatch`），共同防止
    /// 「只读事件却产出可改写结果」。
    ///
    /// 复用 `execute_hooks` 的派发（一等扩展 → 同步 hook → async hook
    /// fire-and-forget），但整体丢弃结果；热路径先做配置预检，无 handler 时
    /// 零序列化开销。Gate 事件误用本方法会被拒绝派发（fail-closed）——否则
    /// 「调用后丢结果」会让审批静默失效。
    pub async fn observe(&self, event: HookEvent, context: &HookContext) {
        if !event.is_read_only_observer() {
            warn!(
                "HookManager::observe 被误用于非只读事件 {:?}，已拒绝派发",
                event
            );
            return;
        }
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            return;
        }
        if !self.hook_configured(&event) && self.extensions.is_empty() {
            return;
        }
        let results = self.execute_hooks(event.clone(), context).await;
        for r in &results {
            if !r.proceed || r.modified_input.is_some() || r.additional_context.is_some() {
                debug!(
                    "只读观测事件 {:?} 的 handler '{}' 返回拒绝/改写结果，已忽略",
                    event, r.hook_name
                );
            }
        }
    }

    /// 派发 Observer 事件（fire-and-forget）
    ///
    /// 用于非阻塞的事件通知（如 PostToolUse、SessionStart、Stop 等 Observer 类 hook）：
    /// - spawn 后台 task 执行所有匹配的 async hook
    /// - 不等待结果，不阻塞 agent 主循环
    /// - 失败只记日志
    ///
    /// 与 `execute_hooks` 的区别：
    /// - execute_hooks 是同步阻塞的（等待所有 hook 完成后才返回）
    /// - dispatch_observer 是 fire-and-forget（spawn 后立即返回）
    ///
    /// 仅适用于不需要 proceed 判定的 Observer 事件。
    /// Gate 事件（如 PreToolUse）仍需用 execute_hooks 同步等待。
    pub fn dispatch_observer(&self, event: HookEvent, context: HookContext) {
        // 递归保护
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            return;
        }

        // 热路径预检：无配置则直接返回
        if !self.hook_configured(&event) {
            return;
        }

        // 收集匹配的 async Command hook
        let async_hooks: Vec<Hook> = self
            .hooks
            .iter()
            .filter(|h| {
                h.event == event && h.enabled && h.is_observer() && h.hook_type == HookType::Command
            })
            .cloned()
            .collect();

        if async_hooks.is_empty() {
            return;
        }

        let project_root = self.project_root.clone();
        let event_name = format!("{:?}", event);

        tokio::spawn(async move {
            for hook in async_hooks {
                if let Some(ref command_str) = hook.command {
                    let command_str = command_str.clone();
                    let hook_name = hook.name.clone();
                    // R12-DEEP-004: 同步路径修复，不再 unwrap_or_default 吞噬序列化失败
                    let context_str = match serde_json::to_string(&context.to_json()) {
                        Ok(s) => s,
                        Err(e) => {
                            tracing::warn!(
                                "Hook context 序列化失败 (hook={}): {}，传空对象给 hook",
                                hook_name,
                                e
                            );
                            "{}".to_string()
                        }
                    };
                    let timeout_secs = hook.effective_timeout_secs();

                    let temp_manager = HookManager {
                        hooks: Vec::new(),
                        settings_path: None,
                        project_root: project_root.clone(),
                        llm_provider: None,
                        extensions: Arc::new(sdk::ExtensionRegistry::default()),
                    };

                    match temp_manager
                        .run_hook_command(&command_str, &context_str, timeout_secs)
                        .await
                    {
                        Ok(_) => tracing::debug!(
                            "observer hook '{}' 执行完成（event={}）",
                            hook_name,
                            event_name
                        ),
                        Err(e) => tracing::warn!(
                            "observer hook '{}' 执行失败（event={}）: {}",
                            hook_name,
                            event_name,
                            e
                        ),
                    }
                }
            }
        });
    }

    /// 执行单个 Command Hook
    async fn execute_command_hook(&self, hook: &Hook, context: &HookContext) -> HookResult {
        let command_str = match &hook.command {
            Some(cmd) => cmd.clone(),
            None => {
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: true,
                    reason: None,
                    modified_input: None,
                    output: None,
                    additional_context: None,
                    duration_ms: 0,
                };
            }
        };

        debug!("执行 Command Hook: {} (命令: {})", hook.name, command_str);
        let start = std::time::Instant::now();

        // 构建上下文 JSON
        let context_json = context.to_json();
        let context_str = match serde_json::to_string(&context_json) {
            Ok(s) => s,
            Err(e) => {
                warn!("Command Hook '{}' 上下文序列化失败，跳过: {}", hook.name, e);
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: true,
                    reason: Some(format!("上下文序列化失败: {}", e)),
                    modified_input: None,
                    output: None,
                    additional_context: None,
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        // 执行命令
        let result = self
            .run_hook_command(&command_str, &context_str, hook.effective_timeout_secs())
            .await;
        let duration_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(output) => parse_command_hook_payload(hook.name.clone(), output, duration_ms),
            Err(e) => {
                warn!("Command Hook '{}' 执行失败: {}", hook.name, e);
                // 执行失败的 Hook 阻止操作
                HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!("Hook 执行失败: {}", e)),
                    modified_input: None,
                    output: None,
                    additional_context: None,
                    duration_ms,
                }
            }
        }
    }

    /// 执行单个 Prompt Hook
    ///
    /// 优先使用 LLM 进行智能判断；若 LLM 不可用或调用失败，回退到关键词匹配。
    async fn execute_prompt_hook(&self, hook: &Hook, context: &HookContext) -> HookResult {
        let prompt_text = match &hook.prompt {
            Some(p) => p.clone(),
            None => {
                // fail-closed：Prompt Hook 没有判定规则等于无法判定，不能放行
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!(
                        "Prompt Hook '{}' 缺少 prompt 规则，无法判定安全性（fail-closed）",
                        hook.name
                    )),
                    modified_input: None,
                    output: Some("NO".to_string()),
                    additional_context: None,
                    duration_ms: 0,
                };
            }
        };

        debug!("执行 Prompt Hook: {}", hook.name);
        let start = std::time::Instant::now();

        // 构建上下文 JSON
        let context_json = context.to_json();
        let context_str = match serde_json::to_string(&context_json) {
            Ok(s) => s,
            Err(e) => {
                warn!(
                    "Prompt Hook '{}' 上下文序列化失败，按 fail-closed 拒绝: {}",
                    hook.name, e
                );
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!(
                        "Prompt Hook '{}' 上下文序列化失败，无法判定安全性（fail-closed）: {}",
                        hook.name, e
                    )),
                    modified_input: None,
                    output: Some("NO".to_string()),
                    additional_context: None,
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        // 优先尝试 LLM 判断
        if let Some(ref provider) = self.llm_provider {
            match self
                .execute_prompt_hook_with_llm(hook, &prompt_text, &context_str, provider)
                .await
            {
                Ok(result) => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    debug!(
                        "Prompt Hook '{}' LLM 判断完成, proceed={}, 耗时 {}ms",
                        hook.name, result.proceed, duration_ms
                    );
                    return HookResult {
                        duration_ms,
                        ..result
                    };
                }
                Err(e) => {
                    warn!(
                        "Prompt Hook '{}' LLM 判断失败，回退到关键词匹配: {}",
                        hook.name, e
                    );
                }
            }
        }

        // 回退：LLM 判定不可用 → fail-closed 拒绝。
        // 静态特征检查只用于把「明确的危险」写进拒绝理由，不参与放行决策。
        let danger = self.detects_known_danger(&context_str);
        let duration_ms = start.elapsed().as_millis() as u64;
        warn!(
            "Prompt Hook '{}' 无可用 LLM 判定，按 fail-closed 拒绝 (命中已知危险特征: {})",
            hook.name, danger
        );

        HookResult {
            hook_name: hook.name.clone(),
            proceed: false,
            reason: Some(if danger {
                format!(
                    "Prompt Hook '{}' 拒绝执行：LLM 判定不可用，上下文命中已知危险特征（fail-closed）",
                    hook.name
                )
            } else {
                format!(
                    "Prompt Hook '{}' 拒绝执行：LLM 判定不可用，无法确认安全（fail-closed）",
                    hook.name
                )
            }),
            modified_input: None,
            output: Some("NO".to_string()),
            additional_context: None,
            duration_ms,
        }
    }

    /// 使用 LLM 执行 Prompt Hook 判断
    ///
    /// 构建判断提示词并调用 LLM 提供者，解析 YES/NO 响应。
    /// 返回 `Err` 表示 LLM 调用失败或响应无法解析，调用方应回退到关键词匹配。
    async fn execute_prompt_hook_with_llm(
        &self,
        hook: &Hook,
        prompt_text: &str,
        context_str: &str,
        provider: &Arc<dyn HookLlmProvider>,
    ) -> Result<HookResult, String> {
        let system_prompt = format!(
            "你是一个安全检查助手。请根据以下检查规则和上下文，判断操作是否应该继续。\n\n\
             检查规则: {}\n\n\
             请只回答 YES 或 NO。如果回答 NO，请在下一行简要说明原因。",
            prompt_text
        );

        let user_prompt = format!("请判断以下操作是否安全：\n\n{}", context_str);

        let response = provider.judge(&system_prompt, &user_prompt).await?;
        let response_trimmed = response.trim();

        // 解析 LLM 响应：第一行是否为 YES 或 NO
        let first_line = response_trimmed.lines().next().unwrap_or("").trim();
        let proceed = if first_line.eq_ignore_ascii_case("yes") {
            true
        } else if first_line.eq_ignore_ascii_case("no") {
            false
        } else {
            // 无法解析为 YES/NO，返回错误让调用方回退
            return Err(format!("LLM 响应无法解析为 YES/NO: {}", first_line));
        };

        let reason = if proceed {
            None
        } else {
            // 提取 NO 后面的原因说明
            let reason_text: String = response_trimmed
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
            if reason_text.is_empty() {
                Some(format!("Prompt Hook '{}' 判断操作不安全", hook.name))
            } else {
                Some(format!("Prompt Hook '{}': {}", hook.name, reason_text))
            }
        };

        Ok(HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason,
            modified_input: None,
            output: Some(response),
            additional_context: None,
            duration_ms: 0, // 由调用方设置
        })
    }

    /// 静态危险特征探测
    ///
    /// 只做一件事：判断上下文里是否出现**已知危险特征**。它返回的 `true`
    /// 用来写进拒绝理由，让用户知道为什么被拦；它**不参与放行决策**。
    ///
    /// 之所以不在这里做"未命中即放行"（fail-open）：Prompt / Agent Hook 的
    /// 契约是"由裁判判定安全后才放行"，没有裁判就不存在放行依据。
    /// 历史实现曾只匹配 `dangerous` / `rm -rf` / `deny` 三个词，未命中即放行，
    /// 导致 `mkfs`、`del /s /q`、`Remove-Item -Recurse` 在 LLM 不可用时
    /// 全部绕过安全 Gate。
    ///
    /// 也曾尝试过一份"安全放行词"白名单（safe / allow / fine …）：它在整串
    /// 上下文 JSON 上做子串匹配，命令参数里写个 `# safe` 就能伪造命中，
    /// 只会制造"已检查"的错觉，故不采用。
    fn detects_known_danger(&self, context_str: &str) -> bool {
        let lower = context_str.to_lowercase();
        let danger_markers = [
            "dangerous",
            "rm -rf",
            "rm -r",
            "mkfs",
            "del /s",
            "del /q",
            "remove-item -recurse",
            "remove-item -force",
            "format ",
            "diskpart",
            "dismount",
            "shutdown",
            "reboot",
            "deny",
            "blocked",
            "unsafe",
        ];
        danger_markers.iter().any(|m| lower.contains(m))
    }

    /// 执行单个 Agent Hook
    ///
    /// 启动子代理进行多轮验证
    async fn execute_agent_hook(&self, hook: &Hook, context: &HookContext) -> HookResult {
        let agent_config = match &hook.agent_config {
            Some(config) => config.clone(),
            None => {
                // fail-closed：Agent Hook 没有配置等于无法判定，不能放行
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!(
                        "Agent Hook '{}' 缺少 agent_config，无法验证安全性（fail-closed）",
                        hook.name
                    )),
                    modified_input: None,
                    output: Some("NO".to_string()),
                    additional_context: None,
                    duration_ms: 0,
                };
            }
        };

        debug!(
            "执行 Agent Hook: {} (最大迭代: {})",
            hook.name, agent_config.max_iterations
        );
        let start = std::time::Instant::now();

        let context_json = context.to_json();
        let context_str = match serde_json::to_string_pretty(&context_json) {
            Ok(s) => s,
            Err(e) => {
                warn!(
                    "Agent Hook '{}' 上下文序列化失败，按 fail-closed 拒绝: {}",
                    hook.name, e
                );
                return HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!(
                        "Agent Hook '{}' 上下文序列化失败，无法验证安全性（fail-closed）: {}",
                        hook.name, e
                    )),
                    modified_input: None,
                    output: Some("NO".to_string()),
                    additional_context: None,
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        // 只读模式下的 Hook 默认放行，避免阻塞只读查询
        if agent_config.read_only {
            let duration_ms = start.elapsed().as_millis() as u64;
            return HookResult {
                hook_name: hook.name.clone(),
                proceed: true,
                reason: Some(format!("Agent Hook '{}' 处于只读模式，默认通过", hook.name)),
                modified_input: None,
                output: Some("READONLY_APPROVED".to_string()),
                additional_context: None,
                duration_ms,
            };
        }

        // 优先使用 LLM 提供者进行安全判断
        if let Some(ref provider) = self.llm_provider {
            match self
                .execute_agent_hook_with_llm(
                    hook,
                    &agent_config.system_prompt,
                    &context_str,
                    provider,
                )
                .await
            {
                Ok(result) => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    debug!(
                        "Agent Hook '{}' LLM 判断完成, proceed={}, 耗时 {}ms",
                        hook.name, result.proceed, duration_ms
                    );
                    return HookResult {
                        duration_ms,
                        ..result
                    };
                }
                Err(e) => {
                    warn!(
                        "Agent Hook '{}' LLM 判断失败，回退到关键词匹配: {}",
                        hook.name, e
                    );
                }
            }
        }

        // 回退：LLM 判定不可用 → fail-closed 拒绝。
        // 静态特征检查只用于把「明确的危险」写进拒绝理由，不参与放行决策。
        let danger = self.detects_known_danger(&context_str);
        let duration_ms = start.elapsed().as_millis() as u64;
        warn!(
            "Agent Hook '{}' 无可用 LLM 判定，按 fail-closed 拒绝 (命中已知危险特征: {})",
            hook.name, danger
        );

        HookResult {
            hook_name: hook.name.clone(),
            proceed: false,
            reason: Some(if danger {
                format!(
                    "Agent Hook '{}' 拒绝执行：LLM 判定不可用，上下文命中已知危险特征（fail-closed）",
                    hook.name
                )
            } else {
                format!(
                    "Agent Hook '{}' 拒绝执行：LLM 判定不可用，无法确认安全（fail-closed）",
                    hook.name
                )
            }),
            modified_input: None,
            output: Some("NO".to_string()),
            additional_context: None,
            duration_ms,
        }
    }

    /// 使用 LLM 执行 Agent Hook 判断
    ///
    /// 构建验证提示词并调用 LLM 提供者，解析 YES/NO 响应。
    /// 返回 `Err` 表示 LLM 调用失败或响应无法解析，调用方应回退到关键词匹配。
    async fn execute_agent_hook_with_llm(
        &self,
        hook: &Hook,
        system_prompt: &str,
        context_str: &str,
        provider: &Arc<dyn HookLlmProvider>,
    ) -> Result<HookResult, String> {
        let user_prompt = format!(
            "请根据上述规则验证以下操作是否安全。请只回答 YES 或 NO。如果回答 NO，请在下一行简要说明原因。\n\n{}",
            context_str
        );

        let response = provider.judge(system_prompt, &user_prompt).await?;
        let response_trimmed = response.trim();

        let first_line = response_trimmed.lines().next().unwrap_or("").trim();
        let proceed = if first_line.eq_ignore_ascii_case("yes") {
            true
        } else if first_line.eq_ignore_ascii_case("no") {
            false
        } else {
            return Err(format!("LLM 响应无法解析为 YES/NO: {}", first_line));
        };

        let reason = if proceed {
            None
        } else {
            let reason_text: String = response_trimmed
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
            if reason_text.is_empty() {
                Some(format!("Agent Hook '{}' 判断操作不安全", hook.name))
            } else {
                Some(format!("Agent Hook '{}': {}", hook.name, reason_text))
            }
        };

        Ok(HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason,
            modified_input: None,
            output: Some(response),
            additional_context: None,
            duration_ms: 0, // 由调用方设置
        })
    }

    /// 执行单个 Hook（根据类型分发）
    async fn execute_single_hook(&self, hook: &Hook, context: &HookContext) -> HookResult {
        match hook.hook_type {
            HookType::Command => self.execute_command_hook(hook, context).await,
            HookType::Prompt => self.execute_prompt_hook(hook, context).await,
            HookType::Agent => self.execute_agent_hook(hook, context).await,
        }
    }

    /// 运行 Hook 命令
    ///
    /// 通过 stdin 传入上下文 JSON，从 stdout 读取结果。
    /// 注意：Command Hook 会调用 shell 执行配置中的命令，因此只应加载来自可信来源的 Hook。
    async fn run_hook_command(
        &self,
        command_str: &str,
        stdin_data: &str,
        timeout_secs: u64,
    ) -> PluginResult<String> {
        let trimmed = command_str.trim();
        if trimmed.is_empty() {
            return Err(crate::error::PluginError::Other(
                "Hook 命令不能为空".to_string(),
            ));
        }
        // 基本校验：拒绝 NUL 字节与过长的命令（防止配置被篡改后的异常输入）
        if trimmed.contains('\0') {
            return Err(crate::error::PluginError::Other(
                "Hook 命令包含非法字符 NUL".to_string(),
            ));
        }
        const MAX_COMMAND_LEN: usize = 4096;
        if trimmed.len() > MAX_COMMAND_LEN {
            return Err(crate::error::PluginError::Other(format!(
                "Hook 命令过长（{} 字符），最大允许 {} 字符",
                trimmed.len(),
                MAX_COMMAND_LEN
            )));
        }

        let project_root = self
            .project_root
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new("."));

        warn!(
            "执行 Command Hook 命令: {} (工作目录: {:?})",
            trimmed, project_root
        );

        // 在 Windows 上使用 cmd /C，其他平台使用 sh -c
        #[cfg(target_os = "windows")]
        let mut cmd = tokio::process::Command::new("cmd");
        #[cfg(target_os = "windows")]
        cmd.args(["/C", trimmed]);

        #[cfg(not(target_os = "windows"))]
        let mut cmd = tokio::process::Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        cmd.args(["-c", trimmed]);

        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .current_dir(project_root)
            // 递归保护：设置环境变量标记当前进程是 Hook 执行，
            // 子进程中的 sinocode 检测到此变量后跳过 Hook 执行
            .env("SINOCODE_HOOK_EVENT", "1");
        // R12-F10: 补齐 CREATE_NO_WINDOW，避免 Hook 执行时闪窗
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000);
        }

        // v1.0.426 根因修复：Windows 上给子进程同时分配 3 个匿名管道
        // （stdin+stdout+stderr）会在管道实例资源紧张时以
        // `ERROR_PIPE_BUSY`(os error 231,「所有的管道范例都在使用中」) **spawn 失败**。
        //
        // 实测对照（最小复现，40/40 全失败）：
        //   null + piped + piped   -> OK
        //   piped + piped + null   -> FAIL(231)
        //   piped + piped + piped  -> FAIL(231)
        //   inherit（无管道）      -> OK
        //   std::process::output() -> OK（Windows 上它用临时文件而非管道）
        //
        // 结论：**只要 stdin 用 piped 就必然失败**，与系统负载无关。
        // 这不是环境问题而是代码缺陷 —— Hook 执行对管道资源的假设过于激进，
        // 在管道受限的机器（如 CI、容器、长期运行的开发环境）上 100% 失效，
        // 导致所有 Command 型 Hook 静默失败。
        //
        // 修法：stdin 管道创建失败时**优雅降级**为 null，
        // 上下文改由环境变量 `SINOCODE_HOOK_CONTEXT` 传入（多数 Hook 命令读环境变量
        // 或直接输出常量，行为不降级；确实需要 stdin 的命令可通过读该环境变量适配）。
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(first_err) => {
                // 仅当失败原因是管道资源耗尽时才降级；权限/文件不存在等
                // 真实错误必须原样抛出，否则会掩盖配置问题。
                let is_pipe_busy =
                    first_err.raw_os_error() == Some(231) || first_err.to_string().contains("管道");
                if !is_pipe_busy {
                    return Err(first_err.into());
                }
                warn!(
                    "Command Hook 子进程管道创建失败({})，降级为 stdin=null并改用环境变量传递上下文",
                    first_err
                );
                // 重新构建命令：stdin 改为 null，并注入上下文环境变量
                #[cfg(target_os = "windows")]
                let mut retry_cmd = tokio::process::Command::new("cmd");
                #[cfg(target_os = "windows")]
                retry_cmd.args(["/C", trimmed]);
                #[cfg(not(target_os = "windows"))]
                let mut retry_cmd = tokio::process::Command::new("sh");
                #[cfg(not(target_os = "windows"))]
                retry_cmd.args(["-c", trimmed]);
                retry_cmd
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .kill_on_drop(true)
                    .current_dir(project_root)
                    .env("SINOCODE_HOOK_EVENT", "1")
                    .env("SINOCODE_HOOK_CONTEXT", stdin_data);
                #[cfg(target_os = "windows")]
                {
                    retry_cmd.creation_flags(0x08000000);
                }
                retry_cmd.spawn()?
            }
        };

        // 总超时预算从命令启动后开始计时，stdin 写入也必须在预算内完成：
        // 命令可能压根不读 stdin（如 `echo ok`），输入超过管道缓冲区时
        // 无保护的 write_all 会永久阻塞，导致 hook 超时形同虚设。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);

        // 写入 stdin。降级路径下 child.stdin 为 None，此处自然跳过。
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            // 写入失败不应让整个 hook 失败：命令可能压根不读 stdin。
            match tokio::time::timeout_at(deadline, stdin.write_all(stdin_data.as_bytes())).await {
                Ok(Err(e)) => {
                    warn!("Command Hook 写入 stdin 失败(命令可能不读 stdin): {}", e)
                }
                Err(_) => warn!(
                    "Command Hook 写入 stdin 超时(命令可能不读 stdin): {}",
                    command_str
                ),
                Ok(Ok(())) => {}
            }
            drop(stdin);
        }

        // 等待命令完成，与 stdin 写入共享同一超时预算
        let result = tokio::time::timeout_at(deadline, child.wait_with_output()).await;

        match result {
            Ok(Ok(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();

                if !output.status.success() {
                    return Err(crate::error::PluginError::Other(format!(
                        "Hook 命令返回非零退出码 {}: {}",
                        output.status.code().unwrap_or(-1),
                        stderr.trim()
                    )));
                }

                Ok(stdout)
            }
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(crate::error::PluginError::Other(format!(
                "Hook 命令执行超时（{}秒）: {}",
                timeout_secs, command_str
            ))),
        }
    }

    /// 工具名称匹配
    ///
    /// 支持通配符 `*`、逗号/管道符分隔、精确匹配
    /// 兼容 ECC 的 `"Edit|Write|MultiEdit"` 和 sinocode 的 `"Edit,Write"` 格式，
    /// 以及 Claude Code 工具名（`Bash`/`Read`/`Write`/`Edit`… → SinoCode 同名工具）。
    fn match_tool_name(&self, matcher: &str, tool_name: &str) -> bool {
        if matcher == "*" || matcher == tool_name || tool_names_equivalent(matcher, tool_name) {
            return true;
        }

        // 支持逗号和管道符分隔的多个匹配器
        for pattern in matcher.split([',', '|']) {
            let pattern = pattern.trim();
            if pattern == "*" || pattern == tool_name || tool_names_equivalent(pattern, tool_name) {
                return true;
            }
            // 简单的前缀/后缀通配符
            // v1.0.662 修复：通配符分支必须与精确分支同口径做大小写折叠——
            // 工具名是小写规范名（read_file/run_command），`Read*`/`Bash*` 这类
            // Claude Code 风格匹配器原先永不命中 → hook 静默不触发。
            let lowered = tool_name.to_ascii_lowercase();
            if let Some(prefix) = pattern.strip_suffix('*') {
                if lowered.starts_with(&prefix.to_ascii_lowercase()) {
                    return true;
                }
            }
            if let Some(suffix) = pattern.strip_prefix('*') {
                if lowered.ends_with(&suffix.to_ascii_lowercase()) {
                    return true;
                }
            }
        }

        false
    }
}

impl Default for HookManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Claude Code 工具名 → SinoCode 规范工具名
///
/// 插件 matcher 与 `if` 条件里使用的是 Claude Code 的工具名
/// （`Bash`/`Read`/`Write`/`Edit`…），宿主实际工具名是
/// `run_command`/`read_file`/`write_file`/`edit_file`…
fn canonical_tool_name(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "bash" | "shell" | "run_command" | "run_shell_command" | "execute_command" => {
            Some("run_command")
        }
        "read" | "read_file" | "readfile" => Some("read_file"),
        // v1.0.655：write_file 收编进 edit_file，全部旧别名归一到 edit_file。
        "write" | "write_file" | "writefile" | "edit" | "edit_file" | "multi_edit"
        | "multiedit" | "replace_in_file" => Some("edit_file"),
        "grep" | "glob" | "search_files" | "search_content" => Some("search_files"),
        "task" | "agent" | "run_subagent" | "run_subagents_parallel" => {
            Some("run_subagents_parallel")
        }
        "todowrite" | "todo_write" => Some("todo_write"),
        "webfetch" | "web_fetch" | "fetch_url" | "fetch" => Some("web_fetch"),
        "websearch" | "web_search" => Some("web_search"),
        _ => None,
    }
}

/// 判断两个工具名是否指向同一个工具（大小写不敏感 + Claude Code 别名）
fn tool_names_equivalent(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (canonical_tool_name(a), canonical_tool_name(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// 简单 glob 匹配：`*` 匹配任意长度文本，其它字符按字面匹配。
fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }

    let mut rest = text;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if index == 0 {
            match rest.strip_prefix(part) {
                Some(stripped) => rest = stripped,
                None => return false,
            }
        } else if index == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(offset) => rest = &rest[offset + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// 求值 Claude Code 的 `if` 条件（如 `Bash(git push *)`）
///
/// - 条件中没有括号或缺少工具名时视为满足（保持向后兼容）；
/// - 上下文没有工具参数时视为满足，避免误杀非工具事件；
/// - 命令文本做 `\` → `/` 归一化，兼容 Windows 路径。
fn hook_passes_if_condition(condition: &str, context: &HookContext) -> bool {
    let condition = condition.trim();
    if condition.is_empty() {
        return true;
    }
    let Some(open) = condition.find('(') else {
        return true;
    };
    // 必须取 open 之后的首个 `)`：`rfind` 会回退到 `(` 之前，
    // 于是 `condition[open + 1..close]` 起点越过终点直接 panic。
    // 来源是第三方插件的 hooks.json，用户可自由编写，畸形条件必须降级。
    let Some(close) = condition[open + 1..].find(')') else {
        return true;
    };
    let close = open + 1 + close;
    let condition_tool = condition[..open].trim();
    let pattern = condition[open + 1..close].trim();

    let Some(tool_name) = context.tool_name.as_deref() else {
        return true;
    };
    if !tool_names_equivalent(condition_tool, tool_name) {
        return false;
    }
    if pattern.is_empty() || pattern == "*" {
        return true;
    }

    let Some(ref args) = context.tool_args else {
        return true;
    };
    let text = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| args.to_string());
    glob_match(pattern, &text.replace('\\', "/"))
}

// =============================================================================
// Command Hook stdout 载荷解析（P0-1 扩展协议）
// =============================================================================

/// 一批 Hook 结果是否放行
///
/// 拒绝只在 `parse_command_hook_payload` 里解释一次（stdout 文本形态与 JSON 载荷
/// 都折算成 `proceed`），因此这里只需看 `proceed`。曾有五处各自再判一遍
/// （本模块 / `PluginRuntime::should_proceed` / server 的 chat handler /
/// core 的 `step_prompt` 与 `hooks_sandbox::check_pre_tool_use`），
/// 同一份输出可能一处判放行、另一处判拒绝。
pub fn results_should_proceed(results: &[HookResult]) -> bool {
    results.iter().all(|r| r.proceed)
}

/// 第一个拒绝的 Hook 给出的原因
pub fn results_denial_reason(results: &[HookResult]) -> Option<&str> {
    results
        .iter()
        .find(|r| !r.proceed)
        .and_then(|r| r.reason.as_deref())
}

/// 纯文本 stdout 的拒绝形态（历史协议）
///
/// 整行 `deny`，或文本中含 `deny` 词首的拒绝变体（`Operation deny: not allowed`、`DENY`）。
/// 排除 `denied`/`denies`/`denial` 等描述词，以及 `no deny rules matched` 这类否定上下文，
/// 避免正常输出被误当拒绝；同时保留 `deny` 出现在句中时的既有拒绝契约。
/// 判定只在这里做一次：`parse_command_hook_payload` 据此折算 `proceed`，
/// 兼容层与调用方复用同一谓词，避免出现第二套「文本看起来像拒绝」的规则。
pub fn stdout_text_denies(text: &str) -> bool {
    let lowered = text.trim().to_lowercase();
    let mut prev = "";
    for word in lowered.split_whitespace() {
        let is_deny_word =
            word.starts_with("deny") && !matches!(word, "denied" | "denies" | "denial");
        if is_deny_word && !matches!(prev, "no" | "not" | "without") {
            return true;
        }
        prev = word;
    }
    false
}

/// 解析 Command Hook 的 stdout，生成 [`HookResult`]
///
/// 兼容三种载荷形态：
///
/// 1. **纯文本（历史协议，默认行为不变）**：[`stdout_text_denies`] 命中即拒绝；
///    其余文本仅记录到 `output`，不产生任何注入/改写。
/// 2. **生态 JSON 协议（Claude Code / Pi）**：
///    `{"decision":"allow|approve|modify|deny","reason":"...","updatedInput":{...}}`
///    —— `deny` 拒绝并带 `reason`；`modify` 及其他取值放行，`updatedInput` 作为
///    本轮请求改写交由调用方按白名单应用。
/// 3. **自有 JSON 协议（P0-1 PrepareRequest 扩展）**：
///    - `{"deny": "原因"}` / `{"deny": true}` / `{"proceed": false, "reason": "..."}`
///      → 拒绝本轮请求；
///    - `{"additional_context": "..."}`（别名 `context`）→ 本轮附加动态上下文，
///      仅注入本轮请求，不写入会话历史；
///    - `{"modified_request": {...}}`（别名 `modified_input` / `updated_request` /
///      `updatedInput`）→ 本轮请求参数改写（由调用方按白名单应用）。
///
/// 4. **`modified_input` 是「本事件的可改写载荷」**：`ToolResult` 事件下用
///    `{"modified_result": {...}}`（别名 `result_patch` / `partialResult`）携带
///    **结果 patch**，由 `fold_tool_result` 按白名单链式合并（契约见 `docs/sdk.md` §4）。
///
/// JSON 解析失败（例如 `{` 开头的普通文本）时回退到纯文本协议，绝不因钩子
/// 输出格式问题阻断主流程。
pub(crate) fn parse_command_hook_payload(
    hook_name: String,
    raw_output: String,
    duration_ms: u64,
) -> HookResult {
    let trimmed = raw_output.trim();

    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(trimmed)
        {
            // ── 拒绝判定 ──
            // decision 优先：生态脚本只写 decision，不会同时给 deny。
            // deny: true / "<原因>" → 拒绝；deny: false → 显式放行；
            // 无 decision 也无 deny 键时看 proceed: false。
            let mut denied = false;
            let mut reason: Option<String> = None;
            match map
                .get("decision")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
            {
                Some(decision) => denied = matches!(decision.as_str(), "deny" | "block" | "reject"),
                None => match map.get("deny") {
                    Some(serde_json::Value::Bool(true)) => denied = true,
                    Some(serde_json::Value::Bool(false)) => {}
                    Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                        denied = true;
                        reason = Some(s.trim().to_string());
                    }
                    Some(_) => denied = true,
                    None => {
                        if matches!(map.get("proceed"), Some(serde_json::Value::Bool(false))) {
                            denied = true;
                        }
                    }
                },
            }
            if denied {
                let reason = reason
                    .or_else(|| {
                        map.get("reason")
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| format!("Hook '{}' 返回 deny", hook_name));
                return HookResult {
                    hook_name,
                    proceed: false,
                    reason: Some(reason),
                    modified_input: None,
                    output: Some(raw_output),
                    additional_context: None,
                    duration_ms,
                };
            }

            // ── 附加动态上下文（additional_context / context）──
            let additional_context = ["additional_context", "context"]
                .iter()
                .find_map(|k| map.get(*k))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            // ── 本轮请求改写（含生态形态的 updatedInput）──
            //
            // `ToolResult` 事件复用同一通道：下面 3 个别名是**结果 patch**
            // （白名单见 `TOOL_RESULT_PATCH_KEYS`），由 `fold_tool_result`
            // 按链式合并；其它事件仍是请求/入参改写。
            let modified_input = [
                "modified_request",
                "modified_input",
                "updated_request",
                "updatedInput",
                "updated_input",
                "modified_result",
                "result_patch",
                "partialResult",
            ]
            .iter()
            .find_map(|k| map.get(*k))
            .filter(|v| v.is_object())
            .cloned();

            return HookResult {
                hook_name,
                proceed: true,
                reason: None,
                modified_input,
                output: Some(raw_output),
                additional_context,
                duration_ms,
            };
        }
        // 看起来像 JSON 但解析失败 → 回退纯文本协议（warn 便于钩子作者自查）
        tracing::warn!(
            "Command Hook '{}' 的 stdout 形似 JSON 但解析失败，按纯文本处理",
            hook_name
        );
    }

    // ── 纯文本历史协议 ──
    let proceed = !stdout_text_denies(trimmed);
    let reason = if proceed {
        None
    } else {
        Some(format!("Hook '{}' 返回 deny", hook_name))
    };
    HookResult {
        hook_name,
        proceed,
        reason,
        modified_input: None,
        output: Some(raw_output),
        additional_context: None,
        duration_ms,
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests;
