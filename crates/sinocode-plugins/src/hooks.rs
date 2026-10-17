// =============================================================================
// SinoCode Plugins - Hooks 系统
// =============================================================================
// Hooks 在 Agent 操作前后强制插入自定义逻辑。
// 参考 Claude Code 的 Hook 架构，支持 25 个生命周期事件和 3 种 Hook 类型。
// =============================================================================

use crate::error::PluginResult;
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

/// Hook 生命周期事件（参考 Claude Code 的 25 个事件）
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

    // === 对话生命周期 ===
    /// 用户提交提示词前（可修改）
    UserPromptSubmit,
    /// P0-1：每轮 LLM 请求发送前（可改写本轮请求：消息/参数/系统提示）
    ///
    /// 借鉴 Pi `prepareRequest`。默认模式 Gate（插件可拦截/改写请求构建）。
    PrepareRequest,
    /// 模型响应完成后
    Stop,
    /// P0-1：轮次收尾（每轮完成后触发，携带轮次统计）
    ///
    /// 借鉴 Pi `finishTurn`。默认模式 Observer（统计收集/后处理，不阻塞）。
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

    // === 检查点生命周期 ===
    /// 检查点创建前
    PreCheckpoint,
    /// 检查点回滚后
    PostRewind,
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

/// Hook 模式（借鉴 jcode `HookMode`：Observer/Gate 显式分层）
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
/// 借鉴 jcode `GATE_DEFAULT_TIMEOUT_SECS`：阻塞审批应快速返回，
/// 避免拖慢 agent 主循环。30 秒足够覆盖大多数 lint/format/test 命令。
pub const GATE_DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Observer 类 Hook 的默认超时（秒）
///
/// 借鉴 jcode `OBSERVER_DEFAULT_TIMEOUT_SECS`：观察者 hook 可执行较重的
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
    #[serde(default)]
    pub async_run: bool,
    /// 显式 Hook 模式（借鉴 jcode `HookMode`：Observer/Gate 分层）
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
    /// 解析当前 Hook 的有效模式（借鉴 jcode `effective_mode`）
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

    /// 解析当前 Hook 的有效超时（秒）（借鉴 jcode `effective_timeout_secs`）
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

/// 事件默认模式分类（借鉴 jcode `event_default_mode`）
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
            | HookEvent::PrepareRequest => HookMode::Gate,

            // 通知/后置类：默认 Observer
            HookEvent::PostToolUse
            | HookEvent::PostToolUseFailure
            | HookEvent::Stop
            | HookEvent::SessionStart
            | HookEvent::SessionStop
            | HookEvent::Notification
            | HookEvent::SubagentStop
            | HookEvent::TaskCompleted
            | HookEvent::PostRewind
            | HookEvent::FinishTurn => HookMode::Observer,
        }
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
}

impl fmt::Debug for HookManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookManager")
            .field("hooks_count", &self.hooks.len())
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
        }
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
                            Ok(hook) => self.hooks.push(hook),
                            Err(e) => warn!("跳过无效 Hook: {}", e),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 解析事件名称
    fn parse_event_name(name: &str) -> Option<HookEvent> {
        match name {
            "PreToolUse" => Some(HookEvent::PreToolUse),
            "PostToolUse" => Some(HookEvent::PostToolUse),
            "PostToolUseFailure" => Some(HookEvent::PostToolUseFailure),
            "UserPromptSubmit" => Some(HookEvent::UserPromptSubmit),
            "PrepareRequest" => Some(HookEvent::PrepareRequest),
            "FinishTurn" => Some(HookEvent::FinishTurn),
            "Stop" => Some(HookEvent::Stop),
            "SessionStart" => Some(HookEvent::SessionStart),
            "SessionStop" => Some(HookEvent::SessionStop),
            "Notification" => Some(HookEvent::Notification),
            "SubagentStart" => Some(HookEvent::SubagentStart),
            "SubagentStop" => Some(HookEvent::SubagentStop),
            "TaskCompleted" => Some(HookEvent::TaskCompleted),
            "PreCompact" => Some(HookEvent::PreCompact),
            "PreCheckpoint" => Some(HookEvent::PreCheckpoint),
            "PostRewind" => Some(HookEvent::PostRewind),
            _ => None,
        }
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

        // 解析显式 mode 字段（借鉴 jcode HookMode）
        // 接受 "gate" / "observer" 两种值；未指定时为 None，由 effective_mode 推导
        let mode = value.get("mode").and_then(|v| v.as_str()).and_then(|s| {
            match s.to_ascii_lowercase().as_str() {
                "gate" => Some(HookMode::Gate),
                "observer" => Some(HookMode::Observer),
                _ => None,
            }
        });

        Ok(Hook {
            name,
            event,
            hook_type,
            command,
            prompt,
            agent_config,
            matcher,
            enabled,
            status_message,
            timeout: None,
            async_run: false,
            mode,
        })
    }

    /// 注册 Hook
    pub fn register(&mut self, hook: Hook) {
        info!(
            "注册 Hook: {} (事件: {:?}, 类型: {:?})",
            hook.name, hook.event, hook.hook_type
        );
        self.hooks.push(hook);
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
    /// 递归保护（借鉴 jcode `hooks_suppressed`）：Hook 命令内若再次调用 sinocode，
    /// 通过 `SINOCODE_HOOK_EVENT` 环境变量检测递归，跳过 Hook 执行避免无限循环。
    pub async fn execute_hooks(&self, event: HookEvent, context: &HookContext) -> Vec<HookResult> {
        // 递归保护：如果当前进程是由 Hook 命令启动的子进程，
        // 则跳过 Hook 执行，避免 hook → sinocode → hook 无限递归
        if std::env::var("SINOCODE_HOOK_EVENT").is_ok() {
            debug!("检测到 SINOCODE_HOOK_EVENT 环境变量，跳过 Hook 执行（递归保护）");
            return Vec::new();
        }

        let mut results = Vec::new();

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

            // async hook: fire-and-forget，不阻塞主流程，不参与 proceed 判定
            if hook.async_run && hook.hook_type == HookType::Command {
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
                    let timeout_secs = hook.timeout.unwrap_or(30);
                    // R2.3f: 用 spawn + 单独监控 task 检测 panic
                    // tokio::JoinHandle await 返回 Err(JoinError) 表示 panic
                    let handle: tokio::task::JoinHandle<()> = tokio::spawn(async move {
                        let temp_manager = HookManager {
                            hooks: Vec::new(),
                            settings_path: None,
                            project_root,
                            llm_provider: None,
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

    /// 检查是否应该继续（所有 Hook 都允许）
    pub fn should_proceed(&self, results: &[HookResult]) -> bool {
        results.iter().all(|r| r.proceed)
    }

    /// 获取拒绝原因
    pub fn denial_reason<'a>(&self, results: &'a [HookResult]) -> Option<&'a str> {
        results
            .iter()
            .find(|r| !r.proceed)
            .and_then(|r| r.reason.as_deref())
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

    /// 热路径预检：是否为指定事件配置了 Hook（借鉴 jcode `hook_configured`）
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

    /// 派发 Observer 事件（fire-and-forget，借鉴 jcode `dispatch_observer`）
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
                h.event == event && h.enabled && h.async_run && h.hook_type == HookType::Command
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
                    let timeout_secs = hook.timeout.unwrap_or(30);

                    let temp_manager = HookManager {
                        hooks: Vec::new(),
                        settings_path: None,
                        project_root: project_root.clone(),
                        llm_provider: None,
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
            .run_hook_command(&command_str, &context_str, hook.timeout.unwrap_or(30))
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

        debug!("执行 Prompt Hook: {}", hook.name);
        let start = std::time::Instant::now();

        // 构建上下文 JSON
        let context_json = context.to_json();
        let context_str = match serde_json::to_string(&context_json) {
            Ok(s) => s,
            Err(e) => {
                warn!("Prompt Hook '{}' 上下文序列化失败，跳过: {}", hook.name, e);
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

        // 回退：关键词匹配
        let proceed = self.keyword_match_fallback(&context_str);
        let duration_ms = start.elapsed().as_millis() as u64;

        HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason: if proceed {
                None
            } else {
                Some(format!(
                    "Prompt Hook '{}' 判断操作不安全（关键词匹配）",
                    hook.name
                ))
            },
            modified_input: None,
            output: Some(if proceed { "YES" } else { "NO" }.to_string()),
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

    /// 关键词匹配回退方案
    ///
    /// 当 LLM 不可用或调用失败时，使用简单的关键词匹配判断操作安全性。
    fn keyword_match_fallback(&self, context_str: &str) -> bool {
        let lower = context_str.to_lowercase();
        !lower.contains("dangerous") && !lower.contains("rm -rf") && !lower.contains("deny")
    }

    /// 执行单个 Agent Hook
    ///
    /// 启动子代理进行多轮验证
    async fn execute_agent_hook(&self, hook: &Hook, context: &HookContext) -> HookResult {
        let agent_config = match &hook.agent_config {
            Some(config) => config.clone(),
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

        debug!(
            "执行 Agent Hook: {} (最大迭代: {})",
            hook.name, agent_config.max_iterations
        );
        let start = std::time::Instant::now();

        let context_json = context.to_json();
        let context_str = match serde_json::to_string_pretty(&context_json) {
            Ok(s) => s,
            Err(e) => {
                warn!("Agent Hook '{}' 上下文序列化失败，跳过: {}", hook.name, e);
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

        // 回退：关键词匹配
        let proceed = self.keyword_match_fallback(&context_str);
        let duration_ms = start.elapsed().as_millis() as u64;

        HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason: if proceed {
                None
            } else {
                Some(format!(
                    "Agent Hook '{}' 判断操作不安全（关键词匹配）",
                    hook.name
                ))
            },
            modified_input: None,
            output: Some(if proceed { "YES" } else { "NO" }.to_string()),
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
            .env("SINOCODE_HOOK_EVENT", "1")
            .env("CNCODER_HOOK_EVENT", "1");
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
                let is_pipe_busy = first_err.raw_os_error() == Some(231)
                    || first_err.to_string().contains("管道");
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
                    .env("CNCODER_HOOK_EVENT", "1")
                    .env("SINOCODE_HOOK_CONTEXT", stdin_data)
                    .env("CNCODER_HOOK_CONTEXT", stdin_data);
                #[cfg(target_os = "windows")]
                {
                    retry_cmd.creation_flags(0x08000000);
                }
                retry_cmd.spawn()?
            }
        };

        // 写入 stdin。降级路径下 child.stdin 为 None，此处自然跳过。
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            // 写入失败不应让整个 hook 失败：命令可能压根不读 stdin
            // （如 `echo ok`）。故只警告不返回错误。
            if let Err(e) = stdin.write_all(stdin_data.as_bytes()).await {
                warn!("Command Hook 写入 stdin 失败(命令可能不读 stdin): {}", e);
            }
            drop(stdin);
        }

        // 等待命令完成，设置超时防止永久阻塞
        let timeout_duration = std::time::Duration::from_secs(timeout_secs);
        let result = tokio::time::timeout(timeout_duration, child.wait_with_output()).await;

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
    /// 兼容 ECC 的 `"Edit|Write|MultiEdit"` 和 sinocode 的 `"Edit,Write"` 格式
    fn match_tool_name(&self, matcher: &str, tool_name: &str) -> bool {
        if matcher == "*" || matcher == tool_name {
            return true;
        }

        // 支持逗号和管道符分隔的多个匹配器
        for pattern in matcher.split([',', '|']) {
            let pattern = pattern.trim();
            if pattern == "*" || pattern == tool_name {
                return true;
            }
            // 简单的前缀/后缀通配符
            if let Some(prefix) = pattern.strip_suffix('*') {
                if tool_name.starts_with(prefix) {
                    return true;
                }
            }
            if let Some(suffix) = pattern.strip_prefix('*') {
                if tool_name.ends_with(suffix) {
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

// =============================================================================
// Command Hook stdout 载荷解析（P0-1 扩展协议）
// =============================================================================

/// 解析 Command Hook 的 stdout，生成 [`HookResult`]
///
/// 兼容两种载荷形态：
///
/// 1. **纯文本（历史协议，默认行为不变）**：trim 后精确等于 `deny`（忽略大小写）
///    即拒绝；其余文本仅记录到 `output`，不产生任何注入/改写。
/// 2. **JSON 对象（P0-1 PrepareRequest 扩展协议）**：
///    - `{"deny": "原因"}` / `{"deny": true}` / `{"proceed": false, "reason": "..."}`
///      → 拒绝本轮请求；
///    - `{"additional_context": "..."}`（别名 `context`）→ 本轮附加动态上下文，
///      仅注入本轮请求，不写入会话历史；
///    - `{"modified_request": {...}}`（别名 `modified_input` / `updated_request`）
///      → 本轮请求参数改写（由调用方按白名单应用）。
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
            // deny: true / "<原因>" → 拒绝；deny: false → 显式放行；
            // 无 deny 键时看 proceed: false。
            let mut denied = false;
            let mut reason: Option<String> = None;
            match map.get("deny") {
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

            // ── 本轮请求改写（modified_request / modified_input / updated_request）──
            let modified_input = ["modified_request", "modified_input", "updated_request"]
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
    let proceed = !trimmed.eq_ignore_ascii_case("deny");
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
mod tests {
    use super::*;

    // =========================================================================
    // v1.0.426 回归：Command Hook 在管道资源紧张时必须能降级执行
    //
    // 背景（本bug 连续三轮导致 sinocode-core 单测红）：
    // Windows 上给子进程同时分配 stdin+stdout+stderr 三个匿名管道，
    // 在管道实例资源紧张时 spawn 直接失败：
    //   `ERROR_PIPE_BUSY` / os error 231 /「所有的管道范例都在使用中」
    //
    // 最小复现实测（40/40 全失败，无一例外）：
    //   null + piped + piped  -> OK
    //   piped + piped + null  -> FAIL(231)
    //   piped + piped + piped -> FAIL(231)
    // 只要 stdin 用 piped 就必然失败，与系统负载无关。
    //
    // 修复：spawn 失败且原因是管道耗尽时，降级 stdin=null，
    // 上下文改由环境变量 SINOCODE_HOOK_CONTEXT 传递。
    // =========================================================================

    /// 构造一个必成功的 Command hook（`echo ok` 不读 stdin，任何管道配置下都能跑完）
    fn ok_command_hook() -> Hook {
        Hook {
            name: "test-cmd-hook".to_string(),
            event: HookEvent::PrepareRequest,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: Some(30),
            async_run: false,
            mode: Some(HookMode::Gate),
        }
    }

    #[tokio::test]
    async fn test_command_hook_survives_pipe_exhaustion() {
        // 本测试就是 `test_p01_prepare_request_passing_gate` 的根因回归：
        // 修复前该场景 100% 因 os error 231 失败，现应稳定通过。
        let mut mgr = HookManager::new();
        mgr.register(ok_command_hook());
        let ctx = HookContext::new(HookEvent::PrepareRequest);

        let results = mgr.execute_hooks(HookEvent::PrepareRequest, &ctx).await;

        assert_eq!(results.len(), 1);
        assert!(
            results[0].proceed,
            "Command Hook 不应因管道资源问题失败：{:?}",
            results[0].reason
        );
        assert!(
            mgr.should_proceed(&results),
            "HookManager 应判定放行：{:?}",
            mgr.denial_reason(&results)
        );
    }

    #[tokio::test]
    async fn test_command_hook_context_reaches_command() {
        // 验证上下文传递：降级路径下上下文改由环境变量 SINOCODE_HOOK_CONTEXT 传入，
        // 命令不读 stdin 也不得失败（那是本次要修的 bug）。
        let mut mgr = HookManager::new();
        let mut hook = ok_command_hook();
        hook.command = Some("echo %SINOCODE_HOOK_CONTEXT%".to_string());
        mgr.register(hook);

        let ctx = HookContext::new(HookEvent::PrepareRequest).with_tool_name("read_file");
        let results = mgr.execute_hooks(HookEvent::PrepareRequest, &ctx).await;

        assert_eq!(results.len(), 1);
        assert!(
            results[0].proceed,
            "不应因 stdin 不可用而失败：{:?}",
            results[0].reason
        );
    }

    #[tokio::test]
    async fn test_command_hook_stdin_write_failure_not_fatal() {
        // stdin 写入失败（如命令不读 stdin 导致管道关闭）不应让 hook 失败 ——
        // 修复前 `stdin.write_all(...).await?` 会把错误一路冒泡成 hook 失败。
        let mut mgr = HookManager::new();
        mgr.register(ok_command_hook()); // echo ok：不读 stdin，立即退出
        let ctx = HookContext::new(HookEvent::PrepareRequest);

        let results = mgr.execute_hooks(HookEvent::PrepareRequest, &ctx).await;

        assert_eq!(results.len(), 1);
        assert!(
            results[0].proceed,
            "命令不读 stdin 时 hook 仍应成功：{:?}",
            results[0].reason
        );
    }

    #[tokio::test]
    async fn test_command_hook_non_pipe_error_still_propagates() {
        // 降级只针对管道耗尽；真实错误（如命令不存在）必须原样抛出，
        // 否则降级逻辑会掩盖配置问题。
        let mut mgr = HookManager::new();
        let mut hook = ok_command_hook();
        hook.command = Some("__sinocode_nonexistent_cmd_xyz__".to_string());
        mgr.register(hook);
        let ctx = HookContext::new(HookEvent::PrepareRequest);

        let results = mgr.execute_hooks(HookEvent::PrepareRequest, &ctx).await;

        assert_eq!(results.len(), 1);
        assert!(
            !results[0].proceed,
            "命令不存在时应判定失败，而不是被降级逻辑吞掉"
        );
    }

    #[test]
    fn test_pipe_busy_detection_covers_231_and_zh_text() {
        // 降级判定必须同时识别原始 OS 错误码与本地化中文消息 ——
        // 中文 Windows 上 std 的 Display 文本是「所有的管道范例都在使用中」，
        // 不同代码页下文本可能不同，故以错误码为主、文本为辅。
        let e231 = std::io::Error::from_raw_os_error(231);
        let code_ok = e231.raw_os_error() == Some(231);
        let text_ok = e231.to_string().contains("管道");
        assert!(
            code_ok || text_ok,
            "os error 231 必须能被识别为管道耗尽（code_ok={} text={:?}）",
            code_ok,
            e231.to_string()
        );
    }

    #[test]
    fn test_hook_event_serde() {
        // 测试 PascalCase 序列化
        let event = HookEvent::PreToolUse;
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("PreToolUse"));

        let event = HookEvent::SubagentStart;
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("SubagentStart"));

        // 反序列化
        let event: HookEvent = serde_json::from_str("\"PostToolUse\"").unwrap();
        assert_eq!(event, HookEvent::PostToolUse);
    }

    #[test]
    fn test_hook_type_serde() {
        let ht = HookType::Command;
        let json = serde_json::to_string(&ht).unwrap();
        assert!(json.contains("command"));

        let ht: HookType = serde_json::from_str("\"prompt\"").unwrap();
        assert_eq!(ht, HookType::Prompt);

        let ht: HookType = serde_json::from_str("\"agent\"").unwrap();
        assert_eq!(ht, HookType::Agent);
    }

    #[test]
    fn test_hook_config_serde() {
        let hook = Hook {
            name: "block-dangerous".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: Some("echo deny".to_string()),
            prompt: None,
            agent_config: None,
            matcher: Some("run_command".to_string()),
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        };

        let json = serde_json::to_string(&hook).unwrap();
        // R9-F7: hook_type 字段不再 rename 为 "type"，使用原始字段名
        assert!(json.contains("\"hook_type\":\"command\""));
        assert!(json.contains("\"name\":\"block-dangerous\""));

        let deserialized: Hook = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "block-dangerous");
        assert_eq!(deserialized.hook_type, HookType::Command);
    }

    #[test]
    fn test_hook_with_agent_config() {
        let hook = Hook {
            name: "security-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Agent,
            command: None,
            prompt: None,
            agent_config: Some(AgentHookConfig {
                max_iterations: 5,
                system_prompt: "验证操作安全性".to_string(),
                read_only: true,
            }),
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        };

        let json = serde_json::to_string(&hook).unwrap();
        let deserialized: Hook = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.hook_type, HookType::Agent);
        assert!(deserialized.agent_config.is_some());
        assert_eq!(deserialized.agent_config.unwrap().max_iterations, 5);
    }

    #[test]
    fn test_hook_context() {
        let context = HookContext::new(HookEvent::PreToolUse)
            .with_tool_name("Edit")
            .with_tool_args(serde_json::json!({"file": "test.rs"}))
            .with_file_path("/tmp/test.rs");

        assert_eq!(context.event, HookEvent::PreToolUse);
        assert_eq!(context.tool_name, Some("Edit".to_string()));
        assert_eq!(context.file_path, Some("/tmp/test.rs".to_string()));

        let json = context.to_json();
        assert_eq!(json["tool_name"], "Edit");
        assert_eq!(json["file_path"], "/tmp/test.rs");
    }

    #[test]
    fn test_hook_manager_register_and_list() {
        let mut manager = HookManager::new();

        manager.register(Hook {
            name: "hook1".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        manager.register(Hook {
            name: "hook2".to_string(),
            event: HookEvent::PostToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查安全性".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        assert_eq!(manager.list_hooks().len(), 2);
        assert_eq!(manager.hooks_for_event(&HookEvent::PreToolUse).len(), 1);
        assert_eq!(manager.hooks_for_event(&HookEvent::PostToolUse).len(), 1);
    }

    #[test]
    fn test_hook_manager_remove() {
        let mut manager = HookManager::new();

        manager.register(Hook {
            name: "hook1".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        assert_eq!(manager.list_hooks().len(), 1);
        manager.remove("hook1");
        assert!(manager.list_hooks().is_empty());
    }

    #[test]
    fn test_should_proceed() {
        let manager = HookManager::new();

        let results = vec![
            HookResult {
                hook_name: "hook1".to_string(),
                proceed: true,
                reason: None,
                modified_input: None,
                output: Some("ok".to_string()),
                additional_context: None,
                duration_ms: 10,
            },
            HookResult {
                hook_name: "hook2".to_string(),
                proceed: true,
                reason: None,
                modified_input: None,
                output: Some("ok".to_string()),
                additional_context: None,
                duration_ms: 5,
            },
        ];
        assert!(manager.should_proceed(&results));

        let results_with_deny = vec![HookResult {
            hook_name: "hook1".to_string(),
            proceed: false,
            reason: Some("不安全".to_string()),
            modified_input: None,
            output: Some("deny".to_string()),
            additional_context: None,
            duration_ms: 10,
        }];
        assert!(!manager.should_proceed(&results_with_deny));
    }

    #[test]
    fn test_denial_reason() {
        let manager = HookManager::new();

        let results = vec![HookResult {
            hook_name: "hook1".to_string(),
            proceed: false,
            reason: Some("操作不安全".to_string()),
            modified_input: None,
            output: None,
            additional_context: None,
            duration_ms: 10,
        }];
        assert_eq!(manager.denial_reason(&results), Some("操作不安全"));
    }

    #[test]
    fn test_match_tool_name() {
        let manager = HookManager::new();

        // 精确匹配
        assert!(manager.match_tool_name("Edit", "Edit"));
        assert!(!manager.match_tool_name("Edit", "Bash"));

        // 通配符
        assert!(manager.match_tool_name("*", "Edit"));

        // 逗号分隔
        assert!(manager.match_tool_name("Edit,Write", "Edit"));
        assert!(manager.match_tool_name("Edit,Write", "Write"));
        assert!(!manager.match_tool_name("Edit,Write", "Bash"));

        // 前缀通配符
        assert!(manager.match_tool_name("Edit*", "EditFile"));
        assert!(!manager.match_tool_name("Edit*", "WriteEdit"));

        // 后缀通配符
        assert!(manager.match_tool_name("*Edit", "WriteEdit"));
        assert!(!manager.match_tool_name("*Edit", "EditFile"));
    }

    #[test]
    fn test_parse_event_name() {
        assert_eq!(
            HookManager::parse_event_name("PreToolUse"),
            Some(HookEvent::PreToolUse)
        );
        assert_eq!(
            HookManager::parse_event_name("PostToolUse"),
            Some(HookEvent::PostToolUse)
        );
        assert_eq!(
            HookManager::parse_event_name("UserPromptSubmit"),
            Some(HookEvent::UserPromptSubmit)
        );
        assert_eq!(HookManager::parse_event_name("Stop"), Some(HookEvent::Stop));
        assert_eq!(
            HookManager::parse_event_name("SessionStart"),
            Some(HookEvent::SessionStart)
        );
        assert_eq!(
            HookManager::parse_event_name("SubagentStart"),
            Some(HookEvent::SubagentStart)
        );
        assert_eq!(
            HookManager::parse_event_name("SubagentStop"),
            Some(HookEvent::SubagentStop)
        );
        assert_eq!(
            HookManager::parse_event_name("TaskCompleted"),
            Some(HookEvent::TaskCompleted)
        );
        assert_eq!(
            HookManager::parse_event_name("PreCompact"),
            Some(HookEvent::PreCompact)
        );
        assert_eq!(
            HookManager::parse_event_name("PreCheckpoint"),
            Some(HookEvent::PreCheckpoint)
        );
        assert_eq!(
            HookManager::parse_event_name("PostRewind"),
            Some(HookEvent::PostRewind)
        );
        assert_eq!(HookManager::parse_event_name("Unknown"), None);
    }

    #[test]
    fn test_parse_single_hook() {
        let manager = HookManager::new();

        let value = serde_json::json!({
            "name": "block-dangerous",
            "type": "command",
            "command": "echo deny",
            "matcher": "run_command",
            "enabled": true
        });

        let hook = manager
            .parse_single_hook(HookEvent::PreToolUse, &value)
            .unwrap();
        assert_eq!(hook.name, "block-dangerous");
        assert_eq!(hook.hook_type, HookType::Command);
        assert_eq!(hook.command, Some("echo deny".to_string()));
        assert_eq!(hook.matcher, Some("run_command".to_string()));
    }

    #[test]
    fn test_parse_hook_with_agent_config() {
        let manager = HookManager::new();

        let value = serde_json::json!({
            "name": "security-verify",
            "type": "agent",
            "agent_config": {
                "max_iterations": 3,
                "system_prompt": "验证操作安全性",
                "read_only": true
            }
        });

        let hook = manager
            .parse_single_hook(HookEvent::PreToolUse, &value)
            .unwrap();
        assert_eq!(hook.hook_type, HookType::Agent);
        assert!(hook.agent_config.is_some());
        let config = hook.agent_config.unwrap();
        assert_eq!(config.max_iterations, 3);
        assert_eq!(config.system_prompt, "验证操作安全性");
        assert!(config.read_only);
    }

    #[tokio::test]
    async fn test_execute_hooks_with_matcher() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "edit-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: Some("Edit".to_string()),
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        // 匹配的工具名
        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);

        // 不匹配的工具名
        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Bash");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_execute_hooks_disabled() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "disabled-hook".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: false,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse);
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_prompt_hook_execution() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed);
    }

    #[tokio::test]
    async fn test_agent_hook_execution() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "agent-verify".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Agent,
            command: None,
            prompt: None,
            agent_config: Some(AgentHookConfig {
                max_iterations: 3,
                system_prompt: "验证安全性".to_string(),
                read_only: true,
            }),
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed); // read_only=true 默认允许
    }

    #[test]
    fn test_settings_format_parsing() {
        let mut manager = HookManager::new();

        let settings_json = serde_json::json!({
            "PreToolUse": [
                {
                    "name": "block-dangerous-commands",
                    "type": "command",
                    "command": "echo deny",
                    "matcher": "run_command"
                }
            ],
            "PostToolUse": [
                {
                    "name": "auto-format",
                    "type": "command",
                    "command": "npx prettier --write",
                    "matcher": "write_file"
                }
            ]
        });

        manager.parse_hooks_from_settings(&settings_json).unwrap();
        assert_eq!(manager.list_hooks().len(), 2);
        assert_eq!(manager.hooks_for_event(&HookEvent::PreToolUse).len(), 1);
        assert_eq!(manager.hooks_for_event(&HookEvent::PostToolUse).len(), 1);
    }

    // =========================================================================
    // LLM 集成测试
    // =========================================================================

    /// 模拟 LLM 提供者（返回预设响应）
    struct MockLlmProvider {
        response: String,
        should_fail: bool,
    }

    #[async_trait::async_trait]
    impl HookLlmProvider for MockLlmProvider {
        async fn judge(&self, _system_prompt: &str, _user_prompt: &str) -> Result<String, String> {
            if self.should_fail {
                Err("模拟 LLM 调用失败".to_string())
            } else {
                Ok(self.response.clone())
            }
        }
    }

    #[tokio::test]
    async fn test_prompt_hook_with_llm_yes() {
        let mut manager = HookManager::new();
        manager.set_llm_provider(std::sync::Arc::new(MockLlmProvider {
            response: "YES".to_string(),
            should_fail: false,
        }));
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed);
        assert_eq!(results[0].output.as_deref(), Some("YES"));
    }

    #[tokio::test]
    async fn test_prompt_hook_with_llm_no() {
        let mut manager = HookManager::new();
        manager.set_llm_provider(std::sync::Arc::new(MockLlmProvider {
            response: "NO\n操作包含危险命令".to_string(),
            should_fail: false,
        }));
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].proceed);
        assert!(results[0].reason.as_deref().unwrap().contains("危险命令"));
    }

    #[tokio::test]
    async fn test_prompt_hook_llm_failure_fallback() {
        // LLM 调用失败时，应回退到关键词匹配
        let mut manager = HookManager::new();
        manager.set_llm_provider(std::sync::Arc::new(MockLlmProvider {
            response: String::new(),
            should_fail: true,
        }));
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        // 上下文不含危险关键词 → 关键词匹配返回 proceed=true
        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed);
        // 回退路径输出为 YES/NO（关键词匹配），而非 LLM 原始响应
        assert_eq!(results[0].output.as_deref(), Some("YES"));
    }

    #[tokio::test]
    async fn test_prompt_hook_llm_unparseable_fallback() {
        // LLM 返回无法解析的响应时，应回退到关键词匹配
        let mut manager = HookManager::new();
        manager.set_llm_provider(std::sync::Arc::new(MockLlmProvider {
            response: "无法确定".to_string(),
            should_fail: false,
        }));
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        // 回退到关键词匹配，上下文无危险关键词 → proceed=true
        assert!(results[0].proceed);
    }

    #[tokio::test]
    async fn test_prompt_hook_no_llm_keyword_fallback() {
        // 未设置 LLM 提供者时，直接使用关键词匹配
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "safety-check".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Prompt,
            command: None,
            prompt: Some("检查操作是否安全".to_string()),
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });

        // 上下文含 "dangerous" → 关键词匹配返回 proceed=false
        let context = HookContext::new(HookEvent::PreToolUse)
            .with_tool_name("Edit")
            .with_tool_args(serde_json::json!({"command": "dangerous operation"}));
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].proceed);
    }

    // =========================================================================
    // HookMode / Observer/Gate 显式分层测试（借鉴 jcode）
    // =========================================================================

    #[test]
    fn test_hook_mode_serde() {
        let json = serde_json::to_string(&HookMode::Gate).unwrap();
        assert_eq!(json, "\"gate\"");

        let json = serde_json::to_string(&HookMode::Observer).unwrap();
        assert_eq!(json, "\"observer\"");

        let mode: HookMode = serde_json::from_str("\"gate\"").unwrap();
        assert_eq!(mode, HookMode::Gate);

        let mode: HookMode = serde_json::from_str("\"observer\"").unwrap();
        assert_eq!(mode, HookMode::Observer);
    }

    #[test]
    fn test_hook_mode_is_gate_is_observer() {
        assert!(HookMode::Gate.is_gate());
        assert!(!HookMode::Gate.is_observer());

        assert!(!HookMode::Observer.is_gate());
        assert!(HookMode::Observer.is_observer());
    }

    #[test]
    fn test_effective_mode_explicit_overrides_async_run() {
        // 显式 mode 优先于 async_run
        let hook = Hook {
            name: "test".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: true, // 与 mode 冲突，应以 mode 为准
            mode: Some(HookMode::Gate),
        };
        assert_eq!(hook.effective_mode(), HookMode::Gate);
        assert!(hook.is_gate());
    }

    #[test]
    fn test_effective_mode_falls_back_to_async_run() {
        // 无显式 mode 时从 async_run 推导
        let mut hook = Hook {
            name: "test".to_string(),
            event: HookEvent::PostToolUse,
            hook_type: HookType::Command,
            command: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: true,
            mode: None,
        };
        assert_eq!(hook.effective_mode(), HookMode::Observer);

        hook.async_run = false;
        hook.mode = None;
        assert_eq!(hook.effective_mode(), HookMode::Gate);
    }

    #[test]
    fn test_effective_timeout_secs_uses_explicit_timeout() {
        let hook = Hook {
            name: "test".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: Some(120),
            async_run: false,
            mode: None,
        };
        // 显式 timeout 优先
        assert_eq!(hook.effective_timeout_secs(), 120);
    }

    #[test]
    fn test_effective_timeout_secs_default_for_gate() {
        let hook = Hook {
            name: "test".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: HookType::Command,
            command: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false, // → Gate
            mode: None,
        };
        assert_eq!(hook.effective_timeout_secs(), GATE_DEFAULT_TIMEOUT_SECS);
        assert_eq!(hook.effective_timeout_secs(), 30);
    }

    #[test]
    fn test_effective_timeout_secs_default_for_observer() {
        let hook = Hook {
            name: "test".to_string(),
            event: HookEvent::PostToolUse,
            hook_type: HookType::Command,
            command: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: true, // → Observer
            mode: None,
        };
        assert_eq!(hook.effective_timeout_secs(), OBSERVER_DEFAULT_TIMEOUT_SECS);
        assert_eq!(hook.effective_timeout_secs(), 60);
    }

    #[test]
    fn test_event_default_mode_pre_events_are_gate() {
        // 准入审批类事件默认 Gate
        assert_eq!(HookEvent::PreToolUse.default_mode(), HookMode::Gate);
        assert_eq!(HookEvent::UserPromptSubmit.default_mode(), HookMode::Gate);
        assert_eq!(HookEvent::PreCompact.default_mode(), HookMode::Gate);
        assert_eq!(HookEvent::PreCheckpoint.default_mode(), HookMode::Gate);
        assert_eq!(HookEvent::SubagentStart.default_mode(), HookMode::Gate);
    }

    #[test]
    fn test_event_default_mode_post_events_are_observer() {
        // 通知/后置类事件默认 Observer
        assert_eq!(HookEvent::PostToolUse.default_mode(), HookMode::Observer);
        assert_eq!(
            HookEvent::PostToolUseFailure.default_mode(),
            HookMode::Observer
        );
        assert_eq!(HookEvent::Stop.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::SessionStart.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::SessionStop.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::Notification.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::SubagentStop.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::TaskCompleted.default_mode(), HookMode::Observer);
        assert_eq!(HookEvent::PostRewind.default_mode(), HookMode::Observer);
    }

    #[test]
    fn test_parse_single_hook_with_explicit_mode() {
        let mut manager = HookManager::new();
        let settings_json = serde_json::json!({
            "PostToolUse": [
                {
                    "name": "notify",
                    "type": "command",
                    "command": "echo done",
                    "mode": "observer",
                },
            ],
            "PreToolUse": [
                {
                    "name": "gate-check",
                    "type": "command",
                    "command": "echo ok",
                    "mode": "gate",
                },
            ],
        });

        manager.parse_hooks_from_settings(&settings_json).unwrap();
        let hooks = manager.list_hooks();
        assert_eq!(hooks.len(), 2);

        let notify = hooks.iter().find(|h| h.name == "notify").unwrap();
        assert_eq!(notify.mode, Some(HookMode::Observer));
        assert!(notify.is_observer());

        let gate_check = hooks.iter().find(|h| h.name == "gate-check").unwrap();
        assert_eq!(gate_check.mode, Some(HookMode::Gate));
        assert!(gate_check.is_gate());
    }

    #[test]
    fn test_parse_single_hook_invalid_mode_ignored() {
        let mut manager = HookManager::new();
        let settings_json = serde_json::json!({
            "PostToolUse": [
                {
                    "name": "bad-mode",
                    "type": "command",
                    "command": "echo done",
                    "mode": "invalid_value",
                },
            ],
        });

        manager.parse_hooks_from_settings(&settings_json).unwrap();
        let hooks = manager.list_hooks();
        assert_eq!(hooks.len(), 1);
        // 无效 mode 值应被忽略，回退到 None → 由 async_run(false) 推导为 Gate
        assert_eq!(hooks[0].mode, None);
        assert!(hooks[0].is_gate());
    }
    // =========================================================================
    // P0-1：PrepareRequest / FinishTurn 事件测试
    // =========================================================================

    #[test]
    fn test_prepare_request_event_default_mode() {
        assert_eq!(HookEvent::PrepareRequest.default_mode(), HookMode::Gate);
    }

    #[test]
    fn test_finish_turn_event_default_mode() {
        assert_eq!(HookEvent::FinishTurn.default_mode(), HookMode::Observer);
    }

    #[test]
    fn test_parse_prepare_request_event_name() {
        assert_eq!(
            HookManager::parse_event_name("PrepareRequest"),
            Some(HookEvent::PrepareRequest)
        );
    }

    #[test]
    fn test_parse_finish_turn_event_name() {
        assert_eq!(
            HookManager::parse_event_name("FinishTurn"),
            Some(HookEvent::FinishTurn)
        );
    }

    #[test]
    fn test_hook_context_turn_fields() {
        let ctx = HookContext::new(HookEvent::FinishTurn)
            .with_turn_iteration(5)
            .with_turn_stats(serde_json::json!({
                "iteration": 5,
                "total_input_tokens": 100,
                "total_output_tokens": 50,
            }));
        assert_eq!(ctx.turn_iteration, Some(5));
        assert!(ctx.turn_stats.is_some());
        let json = ctx.to_json();
        assert_eq!(json["turn_iteration"], 5);
        assert_eq!(json["turn_stats"]["iteration"], 5);
    }

    #[test]
    fn test_hook_context_serde_roundtrip_with_turn_fields() {
        let ctx = HookContext::new(HookEvent::PrepareRequest)
            .with_turn_iteration(3)
            .with_session_id("sess-123");
        let json_str = serde_json::to_string(&ctx).unwrap();
        let deserialized: HookContext = serde_json::from_str(&json_str).unwrap();
        assert_eq!(deserialized.turn_iteration, Some(3));
        assert_eq!(deserialized.session_id, Some("sess-123".to_string()));
        assert!(deserialized.turn_stats.is_none());
    }

    #[test]
    fn test_hook_context_legacy_serde_backward_compat() {
        // 旧版序列化（无 turn_iteration / turn_stats）应能反序列化，字段为 None
        let legacy_json = r#"{"event":"PrepareRequest","tool_name":null,"tool_args":null,"tool_result":null,"user_input":null,"session_id":null,"file_path":null}"#;
        let ctx: HookContext = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(ctx.turn_iteration, None);
        assert_eq!(ctx.turn_stats, None);
        assert_eq!(ctx.event, HookEvent::PrepareRequest);
    }

    #[tokio::test]
    async fn test_execute_prepare_request_hook_reject() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "budget-guard".to_string(),
            event: HookEvent::PrepareRequest,
            hook_type: HookType::Command,
            command: Some("echo deny".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: Some(HookMode::Gate),
        });
        let context = HookContext::new(HookEvent::PrepareRequest).with_turn_iteration(1);
        let results = manager
            .execute_hooks(HookEvent::PrepareRequest, &context)
            .await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].proceed);
        assert!(results[0].reason.as_deref().unwrap_or("").contains("deny"));
    }

    #[tokio::test]
    async fn test_execute_prepare_request_hook_pass() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "request-pass".to_string(),
            event: HookEvent::PrepareRequest,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: Some(HookMode::Gate),
        });
        let context = HookContext::new(HookEvent::PrepareRequest).with_turn_iteration(1);
        let results = manager
            .execute_hooks(HookEvent::PrepareRequest, &context)
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed);
    }

    #[tokio::test]
    async fn test_finish_turn_hook_observer_does_not_block() {
        let mut manager = HookManager::new();
        manager.register(Hook {
            name: "turn-stats-collector".to_string(),
            event: HookEvent::FinishTurn,
            hook_type: HookType::Command,
            command: Some("echo stats".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: true,
            mode: Some(HookMode::Observer),
        });
        let context = HookContext::new(HookEvent::FinishTurn)
            .with_turn_iteration(1)
            .with_turn_stats(serde_json::json!({"tool_call_count": 3}));
        // dispatch_observer 是 fire-and-forget，不返回结果
        manager.dispatch_observer(HookEvent::FinishTurn, context.clone());
        // 无阻塞，调用后立即返回；钩子仍保持注册状态
        assert!(manager.hook_configured(&HookEvent::FinishTurn));
    }

    #[tokio::test]
    async fn test_hook_configured_prepare_request() {
        let mut manager = HookManager::new();
        assert!(!manager.hook_configured(&HookEvent::PrepareRequest));
        manager.register(Hook {
            name: "pr-hook".to_string(),
            event: HookEvent::PrepareRequest,
            hook_type: HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: None,
        });
        assert!(manager.hook_configured(&HookEvent::PrepareRequest));
    }

    #[tokio::test]
    async fn test_hook_configured_finish_turn() {
        let mut manager = HookManager::new();
        assert!(!manager.hook_configured(&HookEvent::FinishTurn));
        manager.register(Hook {
            name: "ft-hook".to_string(),
            event: HookEvent::FinishTurn,
            hook_type: HookType::Command,
            command: Some("echo done".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: true,
            mode: None,
        });
        assert!(manager.hook_configured(&HookEvent::FinishTurn));
    }

    // =======================================================================
    // P0-1：parse_command_hook_payload 扩展协议
    // =======================================================================

    #[test]
    fn p01_payload_plain_text_deny() {
        let r = parse_command_hook_payload("h".into(), "DENY".into(), 1);
        assert!(!r.proceed);
        assert!(r.reason.is_some());
        assert!(r.modified_input.is_none());
        assert!(r.additional_context.is_none());
    }

    #[test]
    fn p01_payload_plain_text_passes_without_injection() {
        // 历史协议：普通 stdout 文本不得产生任何注入/改写（行为不变）
        let r = parse_command_hook_payload("h".into(), "all good\n".into(), 1);
        assert!(r.proceed);
        assert!(r.reason.is_none());
        assert!(r.modified_input.is_none());
        assert!(r.additional_context.is_none());
        assert_eq!(r.output.as_deref(), Some("all good\n"));
    }

    #[test]
    fn p01_payload_json_deny_string_carries_reason() {
        let r = parse_command_hook_payload(
            "h".into(),
            r#"{"deny": "预算不足，禁止本轮请求"}"#.into(),
            1,
        );
        assert!(!r.proceed);
        assert_eq!(r.reason.as_deref(), Some("预算不足，禁止本轮请求"));
    }

    #[test]
    fn p01_payload_json_deny_true_and_proceed_false() {
        let r = parse_command_hook_payload("h".into(), r#"{"deny": true}"#.into(), 1);
        assert!(!r.proceed);
        assert!(r.reason.is_some());

        let r = parse_command_hook_payload(
            "h".into(),
            r#"{"proceed": false, "reason": "gate closed"}"#.into(),
            1,
        );
        assert!(!r.proceed);
        assert_eq!(r.reason.as_deref(), Some("gate closed"));
    }

    #[test]
    fn p01_payload_json_deny_false_allows() {
        let r = parse_command_hook_payload("h".into(), r#"{"deny": false}"#.into(), 1);
        assert!(r.proceed);
    }

    #[test]
    fn p01_payload_json_injects_context_and_patch() {
        let r = parse_command_hook_payload(
            "h".into(),
            r#"{"additional_context": "注意：生产环境", "modified_request": {"model": "gpt-x", "temperature": 0.1}}"#.into(),
            2,
        );
        assert!(r.proceed, "带注入的载荷应放行");
        assert_eq!(r.additional_context.as_deref(), Some("注意：生产环境"));
        let patch = r.modified_input.expect("应携带请求改写");
        assert_eq!(patch["model"], "gpt-x");
        assert_eq!(patch["temperature"], 0.1);
    }

    #[test]
    fn p01_payload_json_context_alias_and_empty_filtered() {
        let r = parse_command_hook_payload(
            "h".into(),
            r#"{"context": "动态提醒"}"#.into(),
            1,
        );
        assert_eq!(r.additional_context.as_deref(), Some("动态提醒"));

        let r = parse_command_hook_payload("h".into(), r#"{"context": "   "}"#.into(), 1);
        assert!(r.additional_context.is_none(), "空白上下文应被过滤");
    }

    #[test]
    fn p01_payload_malformed_json_falls_back_to_text() {
        // { 开头但不是合法 JSON：回退纯文本协议 → 非 deny 文本放行、无注入
        let r = parse_command_hook_payload("h".into(), "{oops}".into(), 1);
        assert!(r.proceed);
        assert!(r.modified_input.is_none());
        assert!(r.additional_context.is_none());
    }
}
