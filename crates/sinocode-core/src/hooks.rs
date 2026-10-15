// =============================================================================
// SinoCode Core - Hooks 生命周期系统 (Agent Lifecycle Hooks)
// =============================================================================
// 借鉴 Cline 的 hooks 系统和 Claude Code 的 hooks 机制：
// - 在 Agent 生命周期的关键节点注入自定义行为
// - 支持多种事件类型：PreToolUse、PostToolUse、PreAgentLoop、PostAgentLoop 等
// - 支持用户自定义 hooks 配置（JSON 文件）
// - 支持命令执行和脚本执行两种 hook 类型
// - 支持条件触发（基于工具名、状态等）
//
// ⚠️ 模块状态：孤岛模块（island）
//    - sinocode-core 的 hooks 模块已完整实现，但 agent.rs 实际使用的是
//      sinocode-plugins 的 HookManager（sinocode_plugins::hooks::HookManager）
//    - 两个模块功能重叠，需要统一
//    - 接入计划：将本模块的类型定义与 sinocode-plugins 的 HookManager 整合
//
// 解决的问题：
//   1. 用户无法在工具执行前后插入自定义逻辑（如自动格式化、lint 检查）
//   2. 无法在 Agent 启动/停止时执行自定义脚本
//   3. 无法根据工具调用结果自动触发后续操作
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info};

// =============================================================================
// Hook 事件类型
// =============================================================================

/// Hook 事件类型（对应 Agent 生命周期的关键节点）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// 会话启动时触发（Agent 初始化后）
    SessionStart,
    /// 会话结束时触发（正常结束或错误退出）
    SessionEnd,
    /// 用户发送消息时触发（消息处理前）
    PreMessage,
    /// 用户消息处理后触发（消息处理后）
    PostMessage,
    /// 工具调用前触发（可阻止工具执行）
    PreToolUse,
    /// 工具调用后触发（可修改工具结果）
    PostToolUse,
    /// Agent 循环开始前触发（每次迭代）
    PreAgentLoop,
    /// Agent 循环结束后触发（每次迭代）
    PostAgentLoop,
    /// 上下文压缩前触发
    PreCompaction,
    /// 上下文压缩后触发
    PostCompaction,
    /// 发生错误时触发
    OnError,
    /// 权限审批请求时触发
    OnApprovalRequest,
    /// 检查点保存时触发
    OnCheckpoint,
    /// 文件被修改时触发（外部或 Agent 修改）
    OnFileChange,
    /// 停止信号（如用户按 Ctrl+C）
    OnStop,
}

impl HookEvent {
    /// 所有可用的事件类型
    pub fn all() -> &'static [HookEvent] {
        &[
            HookEvent::SessionStart,
            HookEvent::SessionEnd,
            HookEvent::PreMessage,
            HookEvent::PostMessage,
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::PreAgentLoop,
            HookEvent::PostAgentLoop,
            HookEvent::PreCompaction,
            HookEvent::PostCompaction,
            HookEvent::OnError,
            HookEvent::OnApprovalRequest,
            HookEvent::OnCheckpoint,
            HookEvent::OnFileChange,
            HookEvent::OnStop,
        ]
    }

    /// 事件类型的显示名称
    pub fn display_name(&self) -> &'static str {
        match self {
            HookEvent::SessionStart => "会话启动",
            HookEvent::SessionEnd => "会话结束",
            HookEvent::PreMessage => "消息处理前",
            HookEvent::PostMessage => "消息处理后",
            HookEvent::PreToolUse => "工具调用前",
            HookEvent::PostToolUse => "工具调用后",
            HookEvent::PreAgentLoop => "Agent 循环前",
            HookEvent::PostAgentLoop => "Agent 循环后",
            HookEvent::PreCompaction => "压缩前",
            HookEvent::PostCompaction => "压缩后",
            HookEvent::OnError => "错误发生",
            HookEvent::OnApprovalRequest => "审批请求",
            HookEvent::OnCheckpoint => "检查点保存",
            HookEvent::OnFileChange => "文件变更",
            HookEvent::OnStop => "停止信号",
        }
    }
}

// =============================================================================
// Hook 执行结果
// =============================================================================

/// Hook 执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookResult {
    /// 是否成功
    pub success: bool,
    /// 输出内容（stdout）
    pub output: String,
    /// 错误内容（stderr）
    pub error: String,
    /// 退出码
    pub exit_code: i32,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
    /// 是否阻止后续操作（PreToolUse 返回非 0 时阻止）
    pub blocked: bool,
    /// 修改后的数据（PostToolUse 可修改工具结果）
    pub modified_data: Option<String>,
}

impl HookResult {
    /// 创建成功结果
    pub fn success(output: String, duration_ms: u64) -> Self {
        Self {
            success: true,
            output,
            error: String::new(),
            exit_code: 0,
            duration_ms,
            blocked: false,
            modified_data: None,
        }
    }

    /// 创建失败结果
    pub fn failure(error: String, exit_code: i32, duration_ms: u64) -> Self {
        Self {
            success: false,
            output: String::new(),
            error,
            exit_code,
            duration_ms,
            blocked: exit_code != 0,
            modified_data: None,
        }
    }

    /// 创建阻止结果（PreToolUse 拒绝执行）
    pub fn blocked(reason: String, duration_ms: u64) -> Self {
        Self {
            success: true,
            output: reason,
            error: String::new(),
            exit_code: 2,
            duration_ms,
            blocked: true,
            modified_data: None,
        }
    }
}

// =============================================================================
// Hook 上下文（传递给 hook 脚本的环境变量）
// =============================================================================

/// Hook 执行上下文
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookContext {
    /// 事件类型
    pub event: HookEvent,
    /// 会话 ID
    pub session_id: Option<String>,
    /// 工作目录
    pub cwd: Option<String>,
    /// 工具名称（PreToolUse/PostToolUse 时）
    pub tool_name: Option<String>,
    /// 工具参数（JSON 字符串）
    pub tool_args: Option<String>,
    /// 工具结果（PostToolUse 时）
    pub tool_result: Option<String>,
    /// 错误信息（OnError 时）
    pub error_message: Option<String>,
    /// 用户消息（PreMessage/PostMessage 时）
    pub user_message: Option<String>,
    /// 时间戳
    pub timestamp: String,
}

impl HookContext {
    /// 转换为环境变量映射
    pub fn to_env_vars(&self) -> HashMap<String, String> {
        let mut vars = HashMap::new();
        vars.insert(
            "SINOCODE_HOOK_EVENT".to_string(),
            format!("{:?}", self.event),
        );
        // CnCoder→SinoCode 更名兼容：同时提供旧变量名（CNCODER_*），老 Hook 脚本仍可读取
        let legacy: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (format!("CNCODER{}", &k["SINOCODE".len()..]), v.clone()))
            .collect();
        for (k, v) in legacy {
            vars.insert(k, v);
        }
        if let Some(ref sid) = self.session_id {
            vars.insert("SINOCODE_SESSION_ID".to_string(), sid.clone());
        }
        if let Some(ref cwd) = self.cwd {
            vars.insert("SINOCODE_CWD".to_string(), cwd.clone());
        }
        if let Some(ref name) = self.tool_name {
            vars.insert("SINOCODE_TOOL_NAME".to_string(), name.clone());
        }
        if let Some(ref args) = self.tool_args {
            vars.insert("SINOCODE_TOOL_ARGS".to_string(), args.clone());
        }
        if let Some(ref result) = self.tool_result {
            vars.insert("SINOCODE_TOOL_RESULT".to_string(), result.clone());
        }
        if let Some(ref err) = self.error_message {
            vars.insert("SINOCODE_ERROR_MESSAGE".to_string(), err.clone());
        }
        if let Some(ref msg) = self.user_message {
            vars.insert("SINOCODE_USER_MESSAGE".to_string(), msg.clone());
        }
        vars.insert("SINOCODE_TIMESTAMP".to_string(), self.timestamp.clone());
        vars
    }
}

// =============================================================================
// Hook 定义
// =============================================================================

/// Hook 触发条件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookCondition {
    /// 匹配的工具名称（正则表达式，仅对 PreToolUse/PostToolUse 有效）
    #[serde(default)]
    pub tool_name_pattern: Option<String>,
    /// 匹配的文件路径模式（仅对 OnFileChange 有效）
    #[serde(default)]
    pub file_pattern: Option<String>,
    /// 仅在特定 AgentMode 下触发
    #[serde(default)]
    pub agent_mode: Option<String>,
    /// 最小触发间隔（秒，防止频繁触发）
    #[serde(default)]
    pub min_interval_secs: Option<u64>,
}

impl HookCondition {
    /// 检查是否匹配工具名称
    pub fn matches_tool(&self, tool_name: &str) -> bool {
        match &self.tool_name_pattern {
            Some(pattern) => {
                // 简单通配符匹配：支持 * 和 ?
                let pattern = pattern.replace("*", ".*").replace("?", ".");
                regex::Regex::new(&format!("^{}$", pattern))
                    .map(|re| re.is_match(tool_name))
                    .unwrap_or(false)
            }
            None => true,
        }
    }

    /// 检查是否匹配文件路径
    pub fn matches_file(&self, file_path: &str) -> bool {
        match &self.file_pattern {
            Some(pattern) => {
                let pattern = pattern.replace("*", ".*").replace("?", ".");
                regex::Regex::new(&format!("^{}$", pattern))
                    .map(|re| re.is_match(file_path))
                    .unwrap_or(false)
            }
            None => true,
        }
    }
}

/// Hook 定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookDefinition {
    /// Hook 名称（唯一标识）
    pub name: String,
    /// 描述
    #[serde(default)]
    pub description: String,
    /// 触发的事件类型
    pub event: HookEvent,
    /// 触发条件（可选）
    #[serde(default)]
    pub condition: Option<HookCondition>,
    /// 执行的命令或脚本路径
    pub command: String,
    /// 命令参数
    #[serde(default)]
    pub args: Vec<String>,
    /// 超时时间（秒）
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
    /// 是否启用
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 是否将上下文通过 stdin 传递给脚本
    #[serde(default)]
    pub pass_context_via_stdin: bool,
    /// 脚本工作目录
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
}

fn default_hook_timeout() -> u64 {
    30
}
fn default_enabled() -> bool {
    true
}

impl HookDefinition {
    /// 创建新的 hook 定义
    pub fn new(name: impl Into<String>, event: HookEvent, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            event,
            condition: None,
            command: command.into(),
            args: Vec::new(),
            timeout_secs: 30,
            enabled: true,
            pass_context_via_stdin: false,
            working_dir: None,
        }
    }

    /// 设置条件
    pub fn with_condition(mut self, condition: HookCondition) -> Self {
        self.condition = Some(condition);
        self
    }

    /// 设置超时
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    /// 检查是否匹配指定事件和上下文
    pub fn matches(&self, event: HookEvent, tool_name: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        if self.event != event {
            return false;
        }
        if let Some(ref condition) = self.condition {
            if let Some(name) = tool_name {
                if !condition.matches_tool(name) {
                    return false;
                }
            }
        }
        true
    }
}

// =============================================================================
// Hook 执行器
// =============================================================================

/// Hook 执行统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookStats {
    /// 总执行次数
    pub total_executions: u64,
    /// 成功次数
    pub success_count: u64,
    /// 失败次数
    pub failure_count: u64,
    /// 阻止次数
    pub blocked_count: u64,
    /// 总耗时（毫秒）
    pub total_duration_ms: u64,
    /// 最后一次执行时间
    pub last_execution: Option<DateTime<Utc>>,
}

/// Hook 管理器
pub struct HookManager {
    /// 注册的 hooks（按事件类型分组）
    hooks: HashMap<HookEvent, Vec<HookDefinition>>,
    /// 执行统计
    stats: HashMap<String, HookStats>,
    /// 上次执行时间（用于频率限制）
    last_execution: HashMap<String, DateTime<Utc>>,
}

impl HookManager {
    /// 创建新的 HookManager
    pub fn new() -> Self {
        Self {
            hooks: HashMap::new(),
            stats: HashMap::new(),
            last_execution: HashMap::new(),
        }
    }

    /// 注册一个 hook
    pub fn register(&mut self, hook: HookDefinition) {
        let event = hook.event;
        let name = hook.name.clone();
        self.hooks.entry(event).or_default().push(hook);
        self.stats.entry(name.clone()).or_default();
        info!("Hook 已注册: {} (事件: {:?})", name, event);
    }

    /// 注册多个 hooks
    pub fn register_all(&mut self, hooks: Vec<HookDefinition>) {
        for hook in hooks {
            self.register(hook);
        }
    }

    /// 从 JSON 配置加载 hooks
    pub fn load_from_config(&mut self, config_path: &std::path::Path) -> Result<usize, String> {
        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("读取 hooks 配置失败: {}", e))?;
        let hooks: Vec<HookDefinition> =
            serde_json::from_str(&content).map_err(|e| format!("解析 hooks 配置失败: {}", e))?;
        let count = hooks.len();
        self.register_all(hooks);
        info!("从配置加载了 {} 个 hooks", count);
        Ok(count)
    }

    /// 获取指定事件的所有 hooks
    pub fn get_hooks(&self, event: HookEvent) -> Vec<&HookDefinition> {
        self.hooks
            .get(&event)
            .map(|v| v.iter().collect())
            .unwrap_or_default()
    }

    /// 获取匹配的 hooks
    pub fn get_matching_hooks(
        &self,
        event: HookEvent,
        tool_name: Option<&str>,
    ) -> Vec<&HookDefinition> {
        self.get_hooks(event)
            .into_iter()
            .filter(|h| h.matches(event, tool_name))
            .collect()
    }

    /// 检查频率限制
    fn check_rate_limit(&self, hook_name: &str, min_interval_secs: Option<u64>) -> bool {
        if let Some(interval) = min_interval_secs {
            if let Some(last) = self.last_execution.get(hook_name) {
                let elapsed = Utc::now().signed_duration_since(*last).num_seconds() as u64;
                if elapsed < interval {
                    debug!(
                        "Hook {} 频率限制: 距上次执行 {}s < {}s",
                        hook_name, elapsed, interval
                    );
                    return false;
                }
            }
        }
        true
    }

    /// 更新统计
    fn update_stats(&mut self, hook_name: &str, result: &HookResult) {
        let stats = self.stats.entry(hook_name.to_string()).or_default();
        stats.total_executions = stats.total_executions.saturating_add(1);
        if result.success {
            stats.success_count = stats.success_count.saturating_add(1);
        } else {
            stats.failure_count = stats.failure_count.saturating_add(1);
        }
        if result.blocked {
            stats.blocked_count = stats.blocked_count.saturating_add(1);
        }
        stats.total_duration_ms = stats.total_duration_ms.saturating_add(result.duration_ms);
        stats.last_execution = Some(Utc::now());
    }

    /// 执行单个 hook
    async fn execute_single(&self, hook: &HookDefinition, context: &HookContext) -> HookResult {
        let start = std::time::Instant::now();

        // 构建命令
        let mut cmd = if hook.command.contains('/') || hook.command.contains('\\') {
            // 脚本路径
            let mut c = tokio::process::Command::new(&hook.command);
            if let Some(ref wd) = hook.working_dir {
                c.current_dir(wd);
            }
            #[cfg(target_os = "windows")]
            {
                c.creation_flags(0x08000000);
            }
            c
        } else {
            // 系统命令
            let mut c = tokio::process::Command::new(&hook.command);
            if let Some(ref wd) = hook.working_dir {
                c.current_dir(wd);
            }
            #[cfg(target_os = "windows")]
            {
                c.creation_flags(0x08000000);
            }
            c
        };

        // 添加参数
        for arg in &hook.args {
            cmd.arg(arg);
        }

        // 设置环境变量
        for (key, value) in context.to_env_vars() {
            cmd.env(key, value);
        }

        // 如果通过 stdin 传递上下文
        // R13-HOOK-1 修复：原实现只设置 stdin(piped) 却从不写入任何数据，导致
        // pass_context_via_stdin 勾选项静默失效——子进程只能读到空输入（EOF）。
        // 现在先将上下文 JSON 预序列化，随后真正写进子进程 stdin 并关闭。
        let stdin_context = if hook.pass_context_via_stdin {
            Some(serde_json::to_string(context).unwrap_or_default())
        } else {
            None
        };
        if stdin_context.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        }

        // 执行命令
        let run = async {
            if let Some(context_json) = stdin_context {
                use tokio::io::AsyncWriteExt;
                let mut child = cmd.spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(context_json.as_bytes()).await?;
                    stdin.shutdown().await?;
                }
                child.wait_with_output().await
            } else {
                cmd.output().await
            }
        };
        let result = match tokio::time::timeout(
            std::time::Duration::from_secs(hook.timeout_secs),
            run,
        )
        .await
        {
            Ok(Ok(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let exit_code = output.status.code().unwrap_or(-1);
                let success = output.status.success();

                if success {
                    HookResult::success(stdout, start.elapsed().as_millis() as u64)
                } else {
                    let mut result =
                        HookResult::failure(stderr, exit_code, start.elapsed().as_millis() as u64);
                    result.output = stdout;
                    result
                }
            }
            Ok(Err(e)) => {
                let error_msg = format!("Hook 执行失败: {}", e);
                error!("{}", error_msg);
                HookResult::failure(error_msg, -1, start.elapsed().as_millis() as u64)
            }
            Err(_) => {
                let error_msg = format!("Hook 执行超时 ({}s): {}", hook.timeout_secs, hook.name);
                error!("{}", error_msg);
                HookResult::failure(error_msg, -1, start.elapsed().as_millis() as u64)
            }
        };

        let duration_ms = start.elapsed().as_millis() as u64;
        debug!(
            "Hook {} 执行完成: success={}, duration={}ms",
            hook.name, result.success, duration_ms
        );

        result
    }

    /// 执行匹配指定事件的所有 hooks
    ///
    /// 返回 (是否被阻止, 修改后的数据)
    pub async fn execute_hooks(
        &mut self,
        event: HookEvent,
        context: &HookContext,
    ) -> (bool, Option<String>) {
        let hooks: Vec<_> = self
            .get_matching_hooks(event, context.tool_name.as_deref())
            .into_iter()
            .cloned()
            .collect();

        if hooks.is_empty() {
            return (false, None);
        }

        debug!("执行 {} 个 hooks for event {:?}", hooks.len(), event);

        let mut blocked = false;
        let mut modified_data: Option<String> = None;

        for hook in &hooks {
            // 检查频率限制
            let min_interval = hook.condition.as_ref().and_then(|c| c.min_interval_secs);
            if !self.check_rate_limit(&hook.name, min_interval) {
                continue;
            }

            let result = self.execute_single(hook, context).await;

            // 更新统计
            self.update_stats(&hook.name, &result);

            // 更新最后执行时间
            self.last_execution.insert(hook.name.clone(), Utc::now());

            // 处理阻止
            if result.blocked {
                blocked = true;
                info!("Hook {} 阻止了操作: {}", hook.name, result.output);
            }

            // 处理修改后的数据
            if let Some(data) = result.modified_data {
                modified_data = Some(data);
            }
        }

        (blocked, modified_data)
    }

    /// 获取统计信息
    pub fn get_stats(&self) -> &HashMap<String, HookStats> {
        &self.stats
    }

    /// 获取所有注册的 hooks
    pub fn list_hooks(&self) -> Vec<&HookDefinition> {
        self.hooks.values().flatten().collect()
    }

    /// 移除 hook
    pub fn remove(&mut self, name: &str) -> bool {
        for hooks in self.hooks.values_mut() {
            if let Some(pos) = hooks.iter().position(|h| h.name == name) {
                hooks.remove(pos);
                self.stats.remove(name);
                self.last_execution.remove(name);
                info!("Hook 已移除: {}", name);
                return true;
            }
        }
        false
    }

    /// 启用/禁用 hook
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> bool {
        for hooks in self.hooks.values_mut() {
            if let Some(hook) = hooks.iter_mut().find(|h| h.name == name) {
                hook.enabled = enabled;
                info!(
                    "Hook {} {}",
                    name,
                    if enabled { "已启用" } else { "已禁用" }
                );
                return true;
            }
        }
        false
    }

    /// 获取 hook 数量
    pub fn count(&self) -> usize {
        self.hooks.values().map(|v| v.len()).sum()
    }
}

impl Default for HookManager {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 内置 Hooks
// =============================================================================

/// 创建内置的默认 hooks
pub fn create_builtin_hooks() -> Vec<HookDefinition> {
    vec![
        // 工具调用后自动格式化（如果安装了 formatter）
        HookDefinition {
            name: "auto-format-on-write".to_string(),
            description: "文件写入后自动格式化".to_string(),
            event: HookEvent::PostToolUse,
            condition: Some(HookCondition {
                tool_name_pattern: Some("write*|edit*".to_string()),
                file_pattern: Some("*.rs|*.py|*.ts|*.js|*.go|*.java".to_string()),
                agent_mode: None,
                min_interval_secs: Some(1),
            }),
            command: "cargo".to_string(),
            args: vec!["fmt".to_string()],
            timeout_secs: 30,
            enabled: false,
            pass_context_via_stdin: false,
            working_dir: None,
        },
        // 会话开始时记录信息
        HookDefinition {
            name: "session-start-log".to_string(),
            description: "会话开始时记录启动信息".to_string(),
            event: HookEvent::SessionStart,
            condition: None,
            command: "echo".to_string(),
            args: vec!["SinoCode session started at $SINOCODE_TIMESTAMP".to_string()],
            timeout_secs: 5,
            enabled: false,
            pass_context_via_stdin: false,
            working_dir: None,
        },
    ]
}

// =============================================================================
// 全局 Hook Manager（单例）
// =============================================================================

static GLOBAL_HOOK_MANAGER: std::sync::OnceLock<Arc<RwLock<HookManager>>> =
    std::sync::OnceLock::new();

/// 获取全局 HookManager
pub fn global_hook_manager() -> Arc<RwLock<HookManager>> {
    GLOBAL_HOOK_MANAGER
        .get_or_init(|| {
            let mut manager = HookManager::new();
            manager.register_all(create_builtin_hooks());
            Arc::new(RwLock::new(manager))
        })
        .clone()
}

/// 便捷函数：触发 hooks
pub async fn trigger_hooks(event: HookEvent, context: &HookContext) -> (bool, Option<String>) {
    let manager = global_hook_manager();
    let mut mgr = manager.write().await;
    mgr.execute_hooks(event, context).await
}

/// 便捷函数：触发 PreToolUse hooks
pub async fn trigger_pre_tool_use(
    tool_name: &str,
    tool_args: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> (bool, Option<String>) {
    let context = HookContext {
        event: HookEvent::PreToolUse,
        session_id: session_id.map(|s| s.to_string()),
        cwd: cwd.map(|s| s.to_string()),
        tool_name: Some(tool_name.to_string()),
        tool_args: Some(tool_args.to_string()),
        tool_result: None,
        error_message: None,
        user_message: None,
        timestamp: Utc::now().to_rfc3339(),
    };
    trigger_hooks(HookEvent::PreToolUse, &context).await
}

/// 便捷函数：触发 PostToolUse hooks
pub async fn trigger_post_tool_use(
    tool_name: &str,
    tool_args: &str,
    tool_result: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> (bool, Option<String>) {
    let context = HookContext {
        event: HookEvent::PostToolUse,
        session_id: session_id.map(|s| s.to_string()),
        cwd: cwd.map(|s| s.to_string()),
        tool_name: Some(tool_name.to_string()),
        tool_args: Some(tool_args.to_string()),
        tool_result: Some(tool_result.to_string()),
        error_message: None,
        user_message: None,
        timestamp: Utc::now().to_rfc3339(),
    };
    trigger_hooks(HookEvent::PostToolUse, &context).await
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hook_definition_matches() {
        let hook = HookDefinition::new("test", HookEvent::PreToolUse, "echo").with_condition(
            HookCondition {
                tool_name_pattern: Some("write*".to_string()),
                file_pattern: None,
                agent_mode: None,
                min_interval_secs: None,
            },
        );

        assert!(hook.matches(HookEvent::PreToolUse, Some("write_file")));
        assert!(hook.matches(HookEvent::PreToolUse, Some("write")));
        assert!(!hook.matches(HookEvent::PreToolUse, Some("read_file")));
        assert!(!hook.matches(HookEvent::PostToolUse, Some("write_file")));
    }

    #[test]
    fn test_hook_context_env_vars() {
        let ctx = HookContext {
            event: HookEvent::PreToolUse,
            session_id: Some("test-session".to_string()),
            cwd: Some("/tmp".to_string()),
            tool_name: Some("write_file".to_string()),
            tool_args: Some(r#"{"path":"test.txt"}"#.to_string()),
            tool_result: None,
            error_message: None,
            user_message: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
        };

        let vars = ctx.to_env_vars();
        assert_eq!(vars.get("SINOCODE_HOOK_EVENT").unwrap(), "PreToolUse");
        assert_eq!(vars.get("SINOCODE_TOOL_NAME").unwrap(), "write_file");
        assert_eq!(
            vars.get("SINOCODE_TOOL_ARGS").unwrap(),
            r#"{"path":"test.txt"}"#
        );
    }

    #[test]
    fn test_hook_manager_register_and_list() {
        let mut manager = HookManager::new();
        manager.register(HookDefinition::new("hook1", HookEvent::PreToolUse, "echo"));

        assert_eq!(manager.count(), 1);
        let hooks = manager.get_hooks(HookEvent::PreToolUse);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].name, "hook1");
    }

    #[test]
    fn test_hook_manager_remove() {
        let mut manager = HookManager::new();
        manager.register(HookDefinition::new("hook1", HookEvent::PreToolUse, "echo"));
        assert!(manager.remove("hook1"));
        assert_eq!(manager.count(), 0);
    }

    #[test]
    fn test_hook_manager_set_enabled() {
        let mut manager = HookManager::new();
        manager.register(HookDefinition::new("hook1", HookEvent::PreToolUse, "echo"));
        assert!(manager.set_enabled("hook1", false));
        let hooks = manager.get_matching_hooks(HookEvent::PreToolUse, None);
        assert!(hooks.is_empty());
    }

    #[test]
    fn test_condition_matches_tool() {
        let cond = HookCondition {
            tool_name_pattern: Some("write*|edit*".to_string()),
            file_pattern: None,
            agent_mode: None,
            min_interval_secs: None,
        };

        assert!(cond.matches_tool("write_file"));
        assert!(cond.matches_tool("edit_file"));
        assert!(cond.matches_tool("write"));
        assert!(!cond.matches_tool("read_file"));
        assert!(!cond.matches_tool("grep"));
    }

    #[test]
    fn test_condition_matches_file() {
        let cond = HookCondition {
            tool_name_pattern: None,
            file_pattern: Some("*.rs|*.py".to_string()),
            agent_mode: None,
            min_interval_secs: None,
        };

        assert!(cond.matches_file("main.rs"));
        assert!(cond.matches_file("test.py"));
        assert!(!cond.matches_file("README.md"));
    }
}
