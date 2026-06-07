// =============================================================================
// CnCoder Plugins - Hooks 系统
// =============================================================================
// Hooks 在 Agent 操作前后强制插入自定义逻辑。
// 参考 Claude Code 的 Hook 架构，支持 25 个生命周期事件和 3 种 Hook 类型。
// =============================================================================

use crate::error::PluginResult;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::{debug, info, warn};

/// Hook 生命周期事件（参考 Claude Code 的 25 个事件）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "PascalCase")]
pub enum HookEvent {
    // === 工具生命周期 ===
    /// 工具执行前（可阻止）
    PreToolUse,
    /// 工具执行后
    PostToolUse,

    // === 对话生命周期 ===
    /// 用户提交提示词前（可修改）
    UserPromptSubmit,
    /// 模型响应完成后
    Stop,

    // === 会话生命周期 ===
    /// 会话开始/恢复/压缩后
    SessionStart,
    /// 会话停止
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
    #[serde(rename = "type")]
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
}

impl HookManager {
    /// 创建 Hook 管理器
    pub fn new() -> Self {
        Self {
            hooks: Vec::new(),
            settings_path: None,
            project_root: None,
        }
    }

    /// 设置项目根目录
    pub fn set_project_root(&mut self, root: PathBuf) {
        self.project_root = Some(root);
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
    pub async fn execute_hooks(
        &self,
        event: HookEvent,
        context: &HookContext,
    ) -> Vec<HookResult> {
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

    /// 按 event 过滤 Hook
    pub fn hooks_for_event(&self, event: &HookEvent) -> Vec<&Hook> {
        self.hooks.iter().filter(|h| &h.event == event).collect()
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
        let context_str = serde_json::to_string(&context_json).unwrap_or_default();

        // 执行命令
        let result = self.run_hook_command(&command_str, &context_str).await;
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
    /// 使用轻量模型判断 yes/no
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

        // 构建判断请求
        let context_json = context.to_json();
        let _judgment_prompt = format!(
            "你是一个安全检查助手。请根据以下上下文判断操作是否应该继续。\n\n\
             检查规则: {}\n\n\
             上下文: {}\n\n\
             请只回答 YES 或 NO。如果回答 NO，请在下一行说明原因。",
            prompt_text,
            serde_json::to_string_pretty(&context_json).unwrap_or_default()
        );

        // 当前骨架实现：使用简单的关键词匹配模拟 LLM 判断
        // TODO: 集成轻量模型 (如 Haiku) 进行实际判断
        let context_str = serde_json::to_string(&context_json).unwrap_or_default();
        let proceed = !context_str.to_lowercase().contains("dangerous")
            && !context_str.to_lowercase().contains("rm -rf")
            && !context_str.to_lowercase().contains("deny");

        let duration_ms = start.elapsed().as_millis() as u64;

        HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason: if proceed {
                None
            } else {
                Some(format!("Prompt Hook '{}' 判断操作不安全", hook.name))
            },
            modified_input: None,
            output: Some(if proceed { "YES" } else { "NO" }.to_string()),
            duration_ms,
        }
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

        // 当前骨架实现：模拟子代理验证
        // TODO: 集成 SubagentManager 进行实际的多轮验证
        let context_json = context.to_json();
        let _verification_prompt = format!(
            "{}\n\n请验证以下操作是否安全:\n{}",
            agent_config.system_prompt,
            serde_json::to_string_pretty(&context_json).unwrap_or_default()
        );

        // 简单模拟：只读模式下默认允许
        let proceed = agent_config.read_only;

        let duration_ms = start.elapsed().as_millis() as u64;

        HookResult {
            hook_name: hook.name.clone(),
            proceed,
            reason: if proceed {
                None
            } else {
                Some(format!("Agent Hook '{}' 验证未通过", hook.name))
            },
            modified_input: None,
            output: Some(if proceed { "APPROVED" } else { "REJECTED" }.to_string()),
            duration_ms,
        }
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
    /// 通过 stdin 传入上下文 JSON，从 stdout 读取结果
    async fn run_hook_command(
        &self,
        command_str: &str,
        stdin_data: &str,
    ) -> PluginResult<String> {
        let project_root = self
            .project_root
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new("."));

        // 在 Windows 上使用 cmd /C，其他平台使用 sh -c
        #[cfg(target_os = "windows")]
        let mut cmd = tokio::process::Command::new("cmd");
        #[cfg(target_os = "windows")]
        cmd.args(["/C", command_str]);

        #[cfg(not(target_os = "windows"))]
        let mut cmd = tokio::process::Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        cmd.args(["-c", command_str]);

        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(project_root);

        let mut child = cmd.spawn()?;

        // 写入 stdin
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(stdin_data.as_bytes()).await?;
            drop(stdin);
        }

        // 等待命令完成
        let output = child.wait_with_output().await?;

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

    /// 工具名称匹配
    ///
    /// 支持通配符 `*`、逗号分隔、精确匹配
    fn match_tool_name(&self, matcher: &str, tool_name: &str) -> bool {
        if matcher == "*" || matcher == tool_name {
            return true;
        }

        // 支持逗号分隔的多个匹配器
        for pattern in matcher.split(',') {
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
        };

        let json = serde_json::to_string(&hook).unwrap();
        assert!(json.contains("\"type\":\"command\""));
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
}
