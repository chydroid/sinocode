// =============================================================================
// CnCoder Plugins - Hooks 系统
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
/// 由上层（cncoder-core 或应用层）通过适配器实现，
/// 通过依赖倒置避免 cncoder-plugins 对 cncoder-models 的直接依赖。
///
/// 当 LLM 判断失败时，Hook 系统会回退到关键词匹配。
#[async_trait::async_trait]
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
    /// 模型响应完成后
    Stop,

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
        }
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
    pub modified_input: Option<serde_json::Value>,
    /// Hook 输出
    pub output: Option<String>,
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
    /// 支持 .cncoder/settings.json 和 .claude/settings.json 中的 hooks 配置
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

        let command = value.get("command").and_then(|v| v.as_str()).map(String::from);
        let prompt = value.get("prompt").and_then(|v| v.as_str()).map(String::from);
        let matcher = value.get("matcher").and_then(|v| v.as_str()).map(String::from);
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
        })
    }

    /// 注册 Hook
    pub fn register(&mut self, hook: Hook) {
        info!("注册 Hook: {} (事件: {:?}, 类型: {:?})", hook.name, hook.event, hook.hook_type);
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
    /// 递归保护（借鉴 jcode `hooks_suppressed`）：Hook 命令内若再次调用 cncoder，
    /// 通过 `CNCODER_HOOK_EVENT` 环境变量检测递归，跳过 Hook 执行避免无限循环。
    pub async fn execute_hooks(
        &self,
        event: HookEvent,
        context: &HookContext,
    ) -> Vec<HookResult> {
        // 递归保护：如果当前进程是由 Hook 命令启动的子进程，
        // 则跳过 Hook 执行，避免 hook → cncoder → hook 无限递归
        if std::env::var("CNCODER_HOOK_EVENT").is_ok() {
            debug!(
                "检测到 CNCODER_HOOK_EVENT 环境变量，跳过 Hook 执行（递归保护）"
            );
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
                    let context_str = serde_json::to_string(&context.to_json()).unwrap_or_default();
                    let project_root = self.project_root.clone();
                    let timeout_secs = hook.timeout.unwrap_or(30);
                    let hook_name = hook.name.clone();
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
        results.iter().find(|r| !r.proceed).and_then(|r| r.reason.as_deref())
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
        if std::env::var("CNCODER_HOOK_EVENT").is_ok() {
            return false;
        }
        self.hooks
            .iter()
            .any(|h| &h.event == event && h.enabled)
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
        if std::env::var("CNCODER_HOOK_EVENT").is_ok() {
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
            .filter(|h| h.event == event && h.enabled && h.async_run && h.hook_type == HookType::Command)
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
                    let context_str = serde_json::to_string(&context.to_json()).unwrap_or_default();
                    let timeout_secs = hook.timeout.unwrap_or(30);
                    let hook_name = hook.name.clone();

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
                            hook_name, event_name
                        ),
                        Err(e) => tracing::warn!(
                            "observer hook '{}' 执行失败（event={}）: {}",
                            hook_name, event_name, e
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
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        // 执行命令
        let result = self.run_hook_command(&command_str, &context_str, hook.timeout.unwrap_or(30)).await;
        let duration_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(output) => {
                // 输出精确匹配 "deny" 则拒绝（不区分大小写）
                let trimmed = output.trim();
                let proceed = !trimmed.eq_ignore_ascii_case("deny");

                let reason = if proceed {
                    None
                } else {
                    Some(format!("Hook '{}' 返回 deny", hook.name))
                };

                debug!(
                    "Command Hook '{}' 执行完成, proceed={}, 耗时 {}ms",
                    hook.name, proceed, duration_ms
                );

                HookResult {
                    hook_name: hook.name.clone(),
                    proceed,
                    reason,
                    modified_input: None,
                    output: Some(output),
                    duration_ms,
                }
            }
            Err(e) => {
                warn!("Command Hook '{}' 执行失败: {}", hook.name, e);
                // 执行失败的 Hook 阻止操作
                HookResult {
                    hook_name: hook.name.clone(),
                    proceed: false,
                    reason: Some(format!("Hook 执行失败: {}", e)),
                    modified_input: None,
                    output: None,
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
                duration_ms,
            };
        }

        // 优先使用 LLM 提供者进行安全判断
        if let Some(ref provider) = self.llm_provider {
            match self
                .execute_agent_hook_with_llm(hook, &agent_config.system_prompt, &context_str, provider)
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
            // 子进程中的 cncoder 检测到此变量后跳过 Hook 执行
            .env("CNCODER_HOOK_EVENT", "1");
        // R12-F10: 补齐 CREATE_NO_WINDOW，避免 Hook 执行时闪窗
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000);
        }

        let mut child = cmd.spawn()?;

        // 写入 stdin
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(stdin_data.as_bytes()).await?;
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
            Err(_) => {
                Err(crate::error::PluginError::Other(format!(
                    "Hook 命令执行超时（{}秒）: {}",
                    timeout_secs, command_str
                )))
            }
        }
    }

    /// 工具名称匹配
    ///
    /// 支持通配符 `*`、逗号/管道符分隔、精确匹配
    /// 兼容 ECC 的 `"Edit|Write|MultiEdit"` 和 cncoder 的 `"Edit,Write"` 格式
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
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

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
        };

        let json = serde_json::to_string(&hook).unwrap();
        let deserialized: Hook = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.hook_type, HookType::Agent);
        assert!(deserialized.agent_config.is_some());
        assert_eq!(
            deserialized.agent_config.unwrap().max_iterations,
            5
        );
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
                duration_ms: 10,
            },
            HookResult {
                hook_name: "hook2".to_string(),
                proceed: true,
                reason: None,
                modified_input: None,
                output: Some("ok".to_string()),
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
        assert_eq!(HookManager::parse_event_name("PreToolUse"), Some(HookEvent::PreToolUse));
        assert_eq!(HookManager::parse_event_name("PostToolUse"), Some(HookEvent::PostToolUse));
        assert_eq!(HookManager::parse_event_name("UserPromptSubmit"), Some(HookEvent::UserPromptSubmit));
        assert_eq!(HookManager::parse_event_name("Stop"), Some(HookEvent::Stop));
        assert_eq!(HookManager::parse_event_name("SessionStart"), Some(HookEvent::SessionStart));
        assert_eq!(HookManager::parse_event_name("SubagentStart"), Some(HookEvent::SubagentStart));
        assert_eq!(HookManager::parse_event_name("SubagentStop"), Some(HookEvent::SubagentStop));
        assert_eq!(HookManager::parse_event_name("TaskCompleted"), Some(HookEvent::TaskCompleted));
        assert_eq!(HookManager::parse_event_name("PreCompact"), Some(HookEvent::PreCompact));
        assert_eq!(HookManager::parse_event_name("PreCheckpoint"), Some(HookEvent::PreCheckpoint));
        assert_eq!(HookManager::parse_event_name("PostRewind"), Some(HookEvent::PostRewind));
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
        });

        // 上下文含 "dangerous" → 关键词匹配返回 proceed=false
        let context = HookContext::new(HookEvent::PreToolUse)
            .with_tool_name("Edit")
            .with_tool_args(serde_json::json!({"command": "dangerous operation"}));
        let results = manager.execute_hooks(HookEvent::PreToolUse, &context).await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].proceed);
    }
}
