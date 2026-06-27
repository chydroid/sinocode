// =============================================================================
// CnCoder Tools - 工具执行器
// =============================================================================
// 工具执行器负责：
// 1. 接收工具调用请求并执行
// 2. 管理执行上下文（工作目录、沙箱配置）
// 3. 超时控制和错误处理
// 4. 执行结果格式化
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::mcp::McpClient;
use crate::registry::ToolRegistry;
use crate::types::{BackgroundProcessInfo, RiskLevel, Tool, ToolCategory, ToolContext, ToolExecutionResult, UndoAction};
use jsonschema::JSONSchema;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::process::Child;
use tokio::sync::Mutex;
use tracing::{debug, warn};

/// 后台进程输出缓冲区（跨异步任务共享）
///
/// 由 spawn 时的读取任务写入，由 check/list 读取。
type OutputBuffer = Arc<Mutex<String>>;

/// 后台进程句柄
///
/// 存储后台运行的子进程及其输出缓冲区。
struct BackgroundProcessHandle {
    /// 子进程
    child: Child,
    /// 命令字符串
    command: String,
    /// 工作目录
    cwd: String,
    /// 启动时间
    started_at: Instant,
    /// stdout 输出缓冲区（由后台读取任务写入）
    stdout: OutputBuffer,
    /// stderr 输出缓冲区（由后台读取任务写入）
    stderr: OutputBuffer,
    /// 是否已完成
    finished: bool,
    /// 退出码
    exit_code: Option<i32>,
}

impl BackgroundProcessHandle {
    /// 转换为可序列化的信息
    async fn to_info(&self, id: u64) -> BackgroundProcessInfo {
        BackgroundProcessInfo {
            id,
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            started_at: self.started_at.elapsed().as_secs(),
            running: !self.finished,
            exit_code: self.exit_code,
            stdout: self.stdout.lock().await.clone(),
            stderr: self.stderr.lock().await.clone(),
        }
    }
}

/// 工具执行器
///
/// 接收工具调用请求，在安全沙箱中执行工具，返回执行结果。
/// 支持 Clone，用于并发执行时跨 tokio::spawn 传递。
#[derive(Clone)]
pub struct ToolExecutor {
    /// 工具注册表
    registry: Arc<ToolRegistry>,

    /// 执行上下文
    context: ToolContext,

    /// MCP 客户端列表（可选，用于执行 MCP 工具）
    mcp_clients: Option<Arc<Mutex<Vec<McpClient>>>>,

    /// 撤销栈（共享，跨 Clone 实例）
    undo_stack: Arc<Mutex<Vec<UndoAction>>>,

    /// 后台进程表（共享，跨 Clone 实例）
    background_processes: Arc<Mutex<HashMap<u64, BackgroundProcessHandle>>>,

    /// 后台进程 ID 计数器（共享，跨 Clone 实例）
    background_process_counter: Arc<AtomicU64>,
}

impl ToolExecutor {
    /// 创建新的工具执行器
    pub fn new(registry: Arc<ToolRegistry>, context: ToolContext) -> Self {
        Self {
            registry,
            context,
            mcp_clients: None,
            undo_stack: Arc::new(Mutex::new(Vec::new())),
            background_processes: Arc::new(Mutex::new(HashMap::new())),
            background_process_counter: Arc::new(AtomicU64::new(1)),
        }
    }

    /// 获取执行上下文
    pub fn context(&self) -> &ToolContext {
        &self.context
    }

    /// 获取执行上下文的可变引用
    pub fn context_mut(&mut self) -> &mut ToolContext {
        &mut self.context
    }

    /// 获取工具注册表
    pub fn registry(&self) -> &Arc<ToolRegistry> {
        &self.registry
    }

    /// 设置 MCP 客户端列表
    ///
    /// 设置后，ToolExecutor 可以执行以 `mcp__` 开头的 MCP 工具。
    pub fn set_mcp_clients(&mut self, clients: Arc<Mutex<Vec<McpClient>>>) {
        self.mcp_clients = Some(clients);
    }

    /// 获取 MCP 客户端列表的引用
    pub fn mcp_clients(&self) -> Option<&Arc<Mutex<Vec<McpClient>>>> {
        self.mcp_clients.as_ref()
    }

    /// 执行工具
    ///
    /// # 参数
    /// - `tool_name`: 工具名称
    /// - `args`: 工具参数（JSON 格式）
    ///
    /// # 返回
    /// 工具执行结果
    ///
    /// # 流程
    /// 1. 查找工具定义
    /// 2. 检查权限（Plan Mode 下只允许只读操作）
    /// 3. 检查风险等级（高风险操作需要审批）
    /// 4. 执行工具
    /// 5. 返回结果
    pub async fn execute(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let start = Instant::now();

        // 1. 查找工具（MCP 工具不在 registry 中，但 mcp__ 前缀的工具名需要特殊处理）
        let is_mcp_tool = tool_name.starts_with("mcp__");

        // 2. Plan Mode 检查：对所有工具生效（包括 MCP 工具）
        if self.context.plan_mode {
            // MCP 工具默认视为高风险（可能产生副作用）
            if is_mcp_tool {
                return Err(ToolError::PermissionDenied(format!(
                    "Plan Mode 下不允许执行 MCP 工具 '{}'（MCP 工具默认视为高风险）",
                    tool_name
                )));
            }
            // 非 MCP 工具：检查风险等级
            let tool = self.registry.get(tool_name);
            if let Some(tool) = tool {
                if tool.risk_level > RiskLevel::Low {
                    return Err(ToolError::PermissionDenied(format!(
                        "Plan Mode 下不允许执行 '{}'（风险等级: {:?}）",
                        tool_name, tool.risk_level
                    )));
                }
            }
        }

        // 3. 风险等级检查（对所有工具生效）
        if !is_mcp_tool {
            let tool = self
                .registry
                .get(tool_name)
                .ok_or_else(|| ToolError::ToolNotFound(tool_name.to_string()))?;

            // 3.1 权限规则检查（对标 Claude Code 的 allow/deny/ask 系统）
            let decision = self.context.permission_rules.check(tool_name, args);
            match decision {
                crate::types::PermissionDecision::Deny => {
                    return Err(ToolError::PermissionDenied(format!(
                        "工具 '{}' 被权限规则拒绝",
                        tool_name
                    )));
                }
                crate::types::PermissionDecision::Ask => {
                    return Err(ToolError::RequiresApproval(format!(
                        "工具 '{}' 需要审批（权限规则要求确认）",
                        tool_name
                    )));
                }
                crate::types::PermissionDecision::Allow => {
                    // 权限规则允许，跳过后续审批检查
                }
                crate::types::PermissionDecision::Default => {
                    // 使用默认行为：基于风险等级和工具配置
                    if tool.requires_approval && !self.context.skip_approval {
                        return Err(ToolError::RequiresApproval(format!(
                            "工具 '{}' 需要审批才能执行",
                            tool_name
                        )));
                    }
                }
            }
        }

        // 3.5. 获取工具定义（用于参数验证和超时配置）
        let tool_def = if !is_mcp_tool {
            self.registry.get(tool_name)
        } else {
            None
        };

        // 3.6. JSON Schema 参数验证
        if let Some(tool) = &tool_def {
            let params_schema = &tool.parameters;
            // 仅当参数 schema 是对象类型时才进行验证
            if params_schema.as_object().is_some() {
                if let Ok(compiled) = JSONSchema::compile(params_schema) {
                    if let Err(errors) = compiled.validate(args) {
                        let error_msgs: Vec<String> = errors
                            .take(5)
                            .map(|e| format!("{}: {}", e.instance_path, e))
                            .collect();
                        return Ok(ToolExecutionResult::failure(
                            tool_name,
                            format!("参数验证失败:\n{}", error_msgs.join("\n")),
                        ));
                    }
                }
            }
        }

        // 3.7. 计算工具超时（优先使用 ToolContext 的覆盖，其次工具默认超时，最后 120 秒）
        let timeout_secs = self
            .context
            .tool_timeouts
            .get(tool_name)
            .copied()
            .or_else(|| tool_def.as_ref().map(|t| t.default_timeout_secs))
            .unwrap_or(120);
        let tool_timeout = Duration::from_secs(timeout_secs);

        // 4. 写操作前自动创建检查点（对所有写操作生效）
        if is_mcp_tool || Self::is_write_operation(tool_name) {
            if let Some(ref callback) = self.context.checkpoint_callback {
                let affected_files = if is_mcp_tool {
                    // MCP 工具可能影响任何文件，无法确定具体文件
                    Vec::new()
                } else {
                    Self::extract_affected_files(tool_name, args)
                };
                let description = format!("自动检查点: {} 执行前", tool_name);
                callback.create_checkpoint_before_write(&description, affected_files).await;
            }

            // 4.5. 捕获撤销操作（仅对非 MCP 的写操作生效）
            if !is_mcp_tool {
                self.capture_undo_action(tool_name, args).await;
            }
        }

        // 5. MCP 工具走 MCP 执行路径
        if is_mcp_tool {
            let result = self.execute_mcp_tool(tool_name, args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }

        // 6. 非 MCP 工具：查找工具定义并执行
        let tool = self
            .registry
            .get(tool_name)
            .ok_or_else(|| ToolError::ToolNotFound(tool_name.to_string()))?;

        tracing::debug!("执行工具: {} (参数: {})", tool_name, args);

        // 6.5. 自定义工具走自定义命令执行路径
        if matches!(tool.category, ToolCategory::Custom(_)) {
            let tool_name_owned = tool_name.to_string();
            let args_owned = args.clone();
            let tool_def = tool.clone();
            let context = self.context.clone();
            let timeout_result = tokio::time::timeout(tool_timeout, async move {
                Self::execute_custom_tool(&tool_name_owned, &args_owned, &tool_def, &context).await
            })
            .await;

            let result = match timeout_result {
                Ok(exec_result) => exec_result?,
                Err(_) => {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!("工具 '{}' 执行超时（{}秒）", tool_name, timeout_secs),
                    )
                    .with_duration(timeout_secs * 1000));
                }
            };

            let duration = start.elapsed().as_millis() as u64;
            let result = result.with_duration(duration);
            self.registry.record_usage(tool_name);
            tracing::debug!("自定义工具执行完成: {} (耗时: {}ms)", tool_name, duration);
            return Ok(result);
        }

        // 6.5. 后台命令执行拦截：run_command 的 run_in_background 参数
        if tool_name == "run_command" {
            if let Some(true) = args.get("run_in_background").and_then(|v| v.as_bool()) {
                // 后台执行模式
                let command = match get_string_arg(args, "command") {
                    Ok(cmd) => cmd,
                    Err(_) => {
                        return Ok(ToolExecutionResult::failure(
                            "run_command",
                            "缺少必需参数 command",
                        ));
                    }
                };

                // 检查危险命令
                if is_dangerous_command(command) {
                    return Ok(ToolExecutionResult::failure(
                        "run_command",
                        format!("危险命令被阻止: {}", command),
                    ));
                }

                let cwd = match get_optional_string_arg(args, "cwd") {
                    Some(p) => match resolve_path(p, &self.context) {
                        Ok(path) => path,
                        Err(e) => return Err(e),
                    },
                    None => PathBuf::from(&self.context.working_dir),
                };

                match self.spawn_background_process(command, &cwd).await {
                    Ok(id) => {
                        let duration = start.elapsed().as_millis() as u64;
                        self.registry.record_usage(tool_name);
                        let msg = format!(
                            "后台命令已启动 (ID: {})\n命令: {}\n目录: {}\n使用 check_command 工具查询状态。",
                            id, command, cwd.display()
                        );
                        return Ok(ToolExecutionResult::success("run_command", msg)
                            .with_duration(duration));
                    }
                    Err(e) => {
                        return Ok(ToolExecutionResult::failure(
                            "run_command",
                            format!("启动后台命令失败: {}", e),
                        ));
                    }
                }
            }
        }

        // 6.6. 后台命令管理工具
        if tool_name == "check_command" {
            let id = match args.get("id").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => {
                    return Ok(ToolExecutionResult::failure(
                        "check_command",
                        "缺少必需参数 id",
                    ));
                }
            };
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            match self.check_background_process(id).await {
                Ok(info) => {
                    let status = if info.running {
                        format!("运行中（已运行 {}s）", info.started_at)
                    } else {
                        format!("已结束（退出码: {:?}）", info.exit_code)
                    };
                    let mut msg = format!(
                        "后台命令 #{}\n命令: {}\n状态: {}\n目录: {}",
                        info.id, info.command, status, info.cwd
                    );
                    if !info.stdout.is_empty() {
                        msg.push_str(&format!("\n--- stdout ---\n{}", info.stdout));
                    }
                    if !info.stderr.is_empty() {
                        msg.push_str(&format!("\n--- stderr ---\n{}", info.stderr));
                    }
                    return Ok(ToolExecutionResult::success("check_command", msg)
                        .with_duration(duration));
                }
                Err(e) => {
                    return Ok(ToolExecutionResult::failure(
                        "check_command",
                        format!("{}", e),
                    )
                    .with_duration(duration));
                }
            }
        }

        if tool_name == "list_background_commands" {
            let processes = self.list_background_processes().await;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            if processes.is_empty() {
                return Ok(ToolExecutionResult::success(
                    "list_background_commands",
                    "没有后台进程",
                )
                .with_duration(duration));
            }
            let mut msg = format!("后台进程列表 (共 {} 个):\n", processes.len());
            for p in &processes {
                let status = if p.running {
                    format!("运行中（{}s）", p.started_at)
                } else {
                    format!("已结束（退出码: {:?}）", p.exit_code)
                };
                msg.push_str(&format!("  #{}: {} [{}]\n", p.id, p.command, status));
            }
            return Ok(ToolExecutionResult::success("list_background_commands", msg)
                .with_duration(duration));
        }

        if tool_name == "kill_background_command" {
            let id = match args.get("id").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => {
                    return Ok(ToolExecutionResult::failure(
                        "kill_background_command",
                        "缺少必需参数 id",
                    ));
                }
            };
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            match self.kill_background_process(id).await {
                Ok(msg) => {
                    return Ok(ToolExecutionResult::success("kill_background_command", msg)
                        .with_duration(duration));
                }
                Err(e) => {
                    return Ok(ToolExecutionResult::failure(
                        "kill_background_command",
                        format!("{}", e),
                    )
                    .with_duration(duration));
                }
            }
        }

        // 7. 分发执行工具（使用工具级超时包装执行）
        let tool_name_owned = tool_name.to_string();
        let args_owned = args.clone();
        let context = self.context.clone();
        let timeout_result = tokio::time::timeout(tool_timeout, async move {
            match_tool_and_execute(&tool_name_owned, &args_owned, &context).await
        })
        .await;

        let result = match timeout_result {
            Ok(exec_result) => exec_result?,
            Err(_) => {
                return Ok(ToolExecutionResult::failure(
                    tool_name,
                    format!("工具 '{}' 执行超时（{}秒）", tool_name, timeout_secs),
                )
                .with_duration(timeout_secs * 1000));
            }
        };

        let duration = start.elapsed().as_millis() as u64;
        let result = result.with_duration(duration);

        // 记录工具使用统计
        self.registry.record_usage(tool_name);

        tracing::debug!("工具执行完成: {} (耗时: {}ms)", tool_name, duration);

        Ok(result)
    }

    /// 批量执行工具（并行）
    ///
    /// 对于标记为 parallelizable 的工具，可以并行执行。
    /// 如果所有工具都可并行且调用数大于 1，使用 join_all 并行执行；
    /// 否则串行执行。
    pub async fn execute_batch(
        &self,
        calls: &[(String, serde_json::Value)],
    ) -> Vec<ToolResult<ToolExecutionResult>> {
        // 检查是否所有调用都可并行
        let can_parallel = calls.iter().all(|(name, _)| {
            self.registry.get(name)
                .map(|t| t.parallelizable)
                .unwrap_or(false) // 未知工具默认不可并行，安全优先
        });

        if can_parallel && calls.len() > 1 {
            // 并行执行
            let futures: Vec<_> = calls.iter()
                .map(|(tool_name, args)| self.execute(tool_name, args))
                .collect();
            futures::future::join_all(futures).await
        } else {
            // 串行执行
            let mut results = Vec::with_capacity(calls.len());
            for (tool_name, args) in calls {
                results.push(self.execute(tool_name, args).await);
            }
            results
        }
    }

    /// 并发执行多个工具调用
    ///
    /// 对标 Claude Code 的 StreamingToolExecutor 并发执行。
    /// 使用 tokio::spawn 并行执行所有工具调用，等待全部完成后返回结果。
    /// 适用于已通过分区器确认可并发执行的工具（只读、无副作用）。
    ///
    /// # 参数
    /// - `calls`: 工具调用列表，每项为 (工具名称, 参数 JSON)
    ///
    /// # 返回
    /// 与输入顺序对应的执行结果列表
    pub async fn execute_concurrent(
        &self,
        calls: &[(String, serde_json::Value)],
    ) -> Vec<ToolResult<ToolExecutionResult>> {
        if calls.is_empty() {
            return Vec::new();
        }

        // 单个调用无需 spawn，直接执行
        if calls.len() == 1 {
            let (tool_name, args) = &calls[0];
            return vec![self.execute(tool_name, args).await];
        }

        // 并发执行：每个工具调用在独立的 tokio 任务中运行
        let mut handles = Vec::with_capacity(calls.len());

        for (tool_name, args) in calls {
            let executor = self.clone();
            let tool_name = tool_name.clone();
            let args = args.clone();
            let handle = tokio::spawn(async move {
                executor.execute(&tool_name, &args).await
            });
            handles.push(handle);
        }

        // 等待所有任务完成，按原始顺序收集结果
        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.await {
                Ok(result) => results.push(result),
                Err(e) => results.push(Err(ToolError::ExecutionFailed {
                    tool: "unknown".to_string(),
                    message: format!("工具执行异常: {}", e),
                })),
            }
        }
        results
    }

    /// 执行 MCP 工具
    ///
    /// 解析 `mcp__{server_name}__{tool_name}` 格式的工具名，
    /// 找到对应的 MCP 客户端并调用工具。
    async fn execute_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        // 解析工具名: mcp__server_name__tool_name
        let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
        if parts.len() != 3 {
            return Err(ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!("无效的 MCP 工具名格式: '{}', 期望格式: mcp__server_name__tool_name", tool_name),
            });
        }
        let server_name = parts[1];
        let actual_tool_name = parts[2];

        // 通过 mcp_clients 调用
        if let Some(clients) = &self.mcp_clients {
            debug!(
                "execute_mcp_tool: 获取 mcp_clients 锁，工具名='{}'，服务器='{}'",
                tool_name, server_name
            );
            let mut clients = clients.lock().await;
            debug!(
                "execute_mcp_tool: 已获取锁，当前共 {} 个 MCP 客户端",
                clients.len()
            );
            for client in clients.iter_mut() {
                // 通过 server_name 精确匹配 MCP 服务器
                if client.server_name() != server_name {
                    continue;
                }
                debug!(
                    "execute_mcp_tool: 找到匹配服务器 '{}'，调用工具 '{}'（60秒超时）",
                    server_name, actual_tool_name
                );
                // MCP 工具调用加 60 秒超时，防止服务器无响应时无限阻塞
                let call_start = std::time::Instant::now();
                let call_result = tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    client.call_tool(actual_tool_name, args.clone()),
                ).await;

                let call_elapsed = call_start.elapsed();
                match call_result {
                    Ok(Ok(result)) => {
                        debug!(
                            "execute_mcp_tool: 工具 '{}' 调用成功，耗时 {:?}",
                            actual_tool_name, call_elapsed
                        );
                        return Ok(result);
                    }
                    Ok(Err(e)) => {
                        warn!(
                            "execute_mcp_tool: 工具 '{}' 调用失败（耗时 {:?}），错误: {}",
                            actual_tool_name, call_elapsed, e
                        );
                        return Err(ToolError::ExecutionFailed {
                            tool: tool_name.to_string(),
                            message: format!("MCP 工具调用失败 (服务器: '{}', 工具: '{}'): {}", server_name, actual_tool_name, e),
                        });
                    }
                    Err(_) => {
                        warn!(
                            "execute_mcp_tool: 工具 '{}' 调用超时（60秒），服务器 '{}' 可能无响应",
                            actual_tool_name, server_name
                        );
                        return Err(ToolError::ExecutionFailed {
                            tool: tool_name.to_string(),
                            message: format!("MCP 工具调用超时 (60秒) (服务器: '{}', 工具: '{}')", server_name, actual_tool_name),
                        });
                    }
                }
            }
            warn!(
                "execute_mcp_tool: 未找到匹配的 MCP 服务器 '{}'（共 {} 个客户端）",
                server_name,
                clients.len()
            );
        } else {
            warn!("execute_mcp_tool: mcp_clients 未初始化，无法执行 MCP 工具");
        }

        Err(ToolError::ToolNotFound(format!(
            "MCP 工具 '{}' 未找到（服务器: '{}'）",
            actual_tool_name, server_name
        )))
    }

    /// 执行自定义工具
    ///
    /// 根据工具定义中的 `custom_command` 和 `custom_args` 执行外部命令。
    /// 参数模板中的 `{{param}}` 占位符会从工具调用参数中替换。
    async fn execute_custom_tool(
        tool_name: &str,
        args: &serde_json::Value,
        tool_def: &Tool,
        context: &ToolContext,
    ) -> ToolResult<ToolExecutionResult> {
        let command = tool_def
            .custom_command
            .as_ref()
            .ok_or_else(|| ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!("自定义工具 '{}' 未配置 command", tool_name),
            })?;

        // 构建命令参数，替换 {{param}} 占位符
        let arg_templates = tool_def.custom_args.clone().unwrap_or_default();
        let mut final_args: Vec<String> = Vec::with_capacity(arg_templates.len());

        for template in &arg_templates {
            let mut rendered = template.clone();
            // 替换所有 {{key}} 占位符为对应的参数值
            if let Some(obj) = args.as_object() {
                for (key, value) in obj {
                    let placeholder = format!("{{{{{}}}}}", key);
                    let replacement = match value {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Number(n) => n.to_string(),
                        serde_json::Value::Bool(b) => b.to_string(),
                        serde_json::Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    rendered = rendered.replace(&placeholder, &replacement);
                }
            }
            final_args.push(rendered);
        }

        // 安全检查：命令不能为空
        if command.is_empty() {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                format!("自定义工具 '{}' 的 command 为空", tool_name),
            ));
        }

        // 检查危险命令黑名单
        let full_command = if final_args.is_empty() {
            command.clone()
        } else {
            format!("{} {}", command, final_args.join(" "))
        };
        if is_dangerous_command(&full_command) {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                format!("危险命令被阻止: {}", full_command),
            ));
        }

        let cwd = PathBuf::from(&context.working_dir);

        tracing::info!("执行自定义工具: {}", tool_name);
        tracing::debug!("自定义工具命令: {} {}", command, final_args.join(" "));

        // 执行命令
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(&final_args)
            .current_dir(&cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let timeout_duration = Duration::from_secs(tool_def.default_timeout_secs);
        let output = tokio::time::timeout(timeout_duration, cmd.output())
            .await
            .map_err(|_| ToolError::TimeoutError(format!(
                "自定义工具 '{}' 执行超时 ({}秒)", tool_name, tool_def.default_timeout_secs
            )))?
            .map_err(|e| ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!("执行自定义工具命令失败: {}", e),
            })?;

        let stdout = truncate_output_smart(&String::from_utf8_lossy(&output.stdout), 50000);
        let stderr = truncate_output_smart(&String::from_utf8_lossy(&output.stderr), 10000);
        let exit_code = output.status.code().unwrap_or(-1);

        let result_content = if output.status.success() {
            if stderr.is_empty() {
                stdout
            } else {
                format!("{}\n[stderr] {}", stdout, stderr)
            }
        } else {
            format!(
                "命令退出码: {}\n[stdout] {}\n[stderr] {}",
                exit_code, stdout, stderr
            )
        };

        Ok(ToolExecutionResult::success(tool_name, result_content))
    }

    // =========================================================================
    // 细粒度撤销/重做
    // =========================================================================

    /// 捕获撤销操作（在执行写操作前调用）
    ///
    /// 根据工具名称和参数，构造对应的撤销操作并压入撤销栈。
    /// 仅对可逆的写操作生效（edit_file, write_file, delete_file,
    /// create_directory, move_file, copy_file）。
    async fn capture_undo_action(&self, tool_name: &str, args: &serde_json::Value) {
        let action = match tool_name {
            "edit_file" => {
                let file_path = args.get("file_path").and_then(|v| v.as_str());
                let old_str = args.get("old_str").and_then(|v| v.as_str());
                let new_str = args.get("new_str").and_then(|v| v.as_str());
                match (file_path, old_str, new_str) {
                    (Some(fp), Some(old), Some(new)) => Some(UndoAction::EditFile {
                        file_path: fp.to_string(),
                        old_str: old.to_string(),
                        new_str: new.to_string(),
                    }),
                    _ => None,
                }
            }
            "write_file" => {
                let file_path = args.get("file_path").and_then(|v| v.as_str());
                file_path.map(|fp| {
                    let original_content = self.read_file_for_undo(fp);
                    UndoAction::WriteFile {
                        file_path: fp.to_string(),
                        original_content,
                    }
                })
            }
            "delete_file" => {
                let file_path = args.get("file_path").and_then(|v| v.as_str());
                file_path.and_then(|fp| {
                    self.read_file_for_undo(fp)
                        .map(|content| UndoAction::DeleteFile {
                            file_path: fp.to_string(),
                            original_content: content,
                        })
                })
            }
            "create_directory" => {
                args.get("path")
                    .and_then(|v| v.as_str())
                    .map(|p| UndoAction::CreateDirectory {
                        path: p.to_string(),
                    })
            }
            "move_file" => {
                let source = args.get("source").and_then(|v| v.as_str());
                let destination = args.get("destination").and_then(|v| v.as_str());
                match (source, destination) {
                    (Some(src), Some(dst)) => Some(UndoAction::MoveFile {
                        source: src.to_string(),
                        destination: dst.to_string(),
                    }),
                    _ => None,
                }
            }
            "copy_file" => {
                args.get("destination")
                    .and_then(|v| v.as_str())
                    .map(|dst| UndoAction::CopyFile {
                        destination: dst.to_string(),
                    })
            }
            _ => None,
        };

        if let Some(action) = action {
            let mut stack = self.undo_stack.lock().await;
            stack.push(action);
        }
    }

    /// 读取文件内容用于撤销（通过 resolve_path 解析路径）
    fn read_file_for_undo(&self, file_path: &str) -> Option<String> {
        let full_path = resolve_path(file_path, &self.context).ok()?;
        std::fs::read_to_string(&full_path).ok()
    }

    /// 撤销最近一次写操作
    ///
    /// 从撤销栈弹出最近的操作并执行反向操作。
    /// 返回撤销操作的描述信息。
    pub async fn undo_last(&self) -> ToolResult<String> {
        let action = {
            let mut stack = self.undo_stack.lock().await;
            stack.pop()
        };

        match action {
            None => Err(ToolError::Internal(
                "撤销栈为空，没有可撤销的操作".to_string(),
            )),
            Some(action) => self.execute_undo_action(action).await,
        }
    }

    /// 执行撤销操作
    async fn execute_undo_action(&self, action: UndoAction) -> ToolResult<String> {
        match action {
            UndoAction::EditFile {
                file_path,
                old_str,
                new_str,
            } => {
                let full_path = resolve_path(&file_path, &self.context)?;
                let content = std::fs::read_to_string(&full_path)
                    .map_err(|e| ToolError::Internal(format!("读取文件失败: {}", e)))?;
                // 将 new_str 替换回 old_str
                if !content.contains(&new_str) {
                    return Err(ToolError::Internal(
                        "无法撤销：文件中未找到替换文本".to_string(),
                    ));
                }
                let new_content = content.replacen(&new_str, &old_str, 1);
                std::fs::write(&full_path, &new_content)
                    .map_err(|e| ToolError::Internal(format!("写入文件失败: {}", e)))?;
                Ok(format!("已撤销 edit_file: {} (恢复旧文本)", file_path))
            }
            UndoAction::WriteFile {
                file_path,
                original_content,
            } => {
                let full_path = resolve_path(&file_path, &self.context)?;
                match original_content {
                    Some(content) => {
                        std::fs::write(&full_path, &content)
                            .map_err(|e| ToolError::Internal(format!("恢复文件失败: {}", e)))?;
                        Ok(format!("已撤销 write_file: {} (恢复原始内容)", file_path))
                    }
                    None => {
                        std::fs::remove_file(&full_path)
                            .map_err(|e| ToolError::Internal(format!("删除文件失败: {}", e)))?;
                        Ok(format!(
                            "已撤销 write_file: {} (删除新创建的文件)",
                            file_path
                        ))
                    }
                }
            }
            UndoAction::DeleteFile {
                file_path,
                original_content,
            } => {
                let full_path = resolve_path(&file_path, &self.context)?;
                // 确保父目录存在
                if let Some(parent) = full_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| ToolError::Internal(format!("创建父目录失败: {}", e)))?;
                }
                std::fs::write(&full_path, &original_content)
                    .map_err(|e| ToolError::Internal(format!("恢复文件失败: {}", e)))?;
                Ok(format!("已撤销 delete_file: {} (重新创建文件)", file_path))
            }
            UndoAction::CreateDirectory { path } => {
                let full_path = resolve_path(&path, &self.context)?;
                std::fs::remove_dir(&full_path)
                    .map_err(|e| ToolError::Internal(format!("删除目录失败: {}", e)))?;
                Ok(format!("已撤销 create_directory: {} (删除空目录)", path))
            }
            UndoAction::MoveFile {
                source,
                destination,
            } => {
                let dest_path = resolve_path(&destination, &self.context)?;
                let src_path = resolve_path(&source, &self.context)?;
                std::fs::rename(&dest_path, &src_path)
                    .map_err(|e| ToolError::Internal(format!("移回文件失败: {}", e)))?;
                Ok(format!("已撤销 move_file: {} -> {}", destination, source))
            }
            UndoAction::CopyFile { destination } => {
                let full_path = resolve_path(&destination, &self.context)?;
                std::fs::remove_file(&full_path)
                    .map_err(|e| ToolError::Internal(format!("删除副本失败: {}", e)))?;
                Ok(format!("已撤销 copy_file: {} (删除副本)", destination))
            }
        }
    }

    /// 获取撤销栈大小
    pub async fn undo_stack_size(&self) -> usize {
        self.undo_stack.lock().await.len()
    }

    /// 清空撤销栈
    pub async fn clear_undo_stack(&self) {
        self.undo_stack.lock().await.clear();
    }

    /// 在后台启动一个命令
    ///
    /// 命令会异步执行，不阻塞当前调用。
    /// 启动后会派生异步任务持续读取 stdout/stderr 管道到共享缓冲区，
    /// 避免管道缓冲区写满导致子进程死锁。
    /// 返回后台进程 ID，可用于后续查询状态。
    pub async fn spawn_background_process(
        &self,
        command: &str,
        cwd: &Path,
    ) -> ToolResult<u64> {
        let (shell, shell_arg) = if cfg!(target_os = "windows") {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };

        let mut child_cmd = tokio::process::Command::new(shell);
        child_cmd
            .arg(shell_arg)
            .arg(command)
            .current_dir(cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        // Windows 下隐藏控制台窗口
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            child_cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = child_cmd
            .spawn()
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "run_command".to_string(),
                message: format!("启动后台命令失败: {}", e),
            })?;

        // 取出管道句柄，启动后台读取任务
        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));

        if let Some(stdout) = child.stdout.take() {
            let buf = stdout_buf.clone();
            tokio::spawn(async move {
                let mut reader = tokio::io::BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            let mut guard = buf.lock().await;
                            guard.push_str(&line);
                            // 限制缓冲区大小，防止无限增长（最多 1MB）
                            if guard.len() > 1_048_576 {
                                let mut truncate_at = guard.len() - 1_048_576;
                                // 确保 truncate_at 在字符边界上，避免 panic
                                while truncate_at < guard.len() && !guard.is_char_boundary(truncate_at) {
                                    truncate_at += 1;
                                }
                                if truncate_at < guard.len() {
                                    let _ = guard.drain(..truncate_at);
                                    guard.insert_str(0, "[...输出已截断...]\n");
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            let buf = stderr_buf.clone();
            tokio::spawn(async move {
                let mut reader = tokio::io::BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let mut guard = buf.lock().await;
                            guard.push_str(&line);
                            if guard.len() > 1_048_576 {
                                let mut truncate_at = guard.len() - 1_048_576;
                                while truncate_at < guard.len() && !guard.is_char_boundary(truncate_at) {
                                    truncate_at += 1;
                                }
                                if truncate_at < guard.len() {
                                    let _ = guard.drain(..truncate_at);
                                    guard.insert_str(0, "[...输出已截断...]\n");
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        let id = self.background_process_counter.fetch_add(1, Ordering::Relaxed);
        let handle = BackgroundProcessHandle {
            child,
            command: command.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            started_at: Instant::now(),
            stdout: stdout_buf,
            stderr: stderr_buf,
            finished: false,
            exit_code: None,
        };

        self.background_processes.lock().await.insert(id, handle);
        Ok(id)
    }

    /// 检查后台进程状态
    ///
    /// 尝试读取输出并检查进程是否已退出。
    /// 返回进程的当前状态信息。
    pub async fn check_background_process(&self, id: u64) -> ToolResult<BackgroundProcessInfo> {
        let mut processes = self.background_processes.lock().await;
        let handle = processes
            .get_mut(&id)
            .ok_or_else(|| ToolError::Internal(format!("后台进程 {} 不存在", id)))?;

        // 如果尚未完成，尝试检查进程状态
        if !handle.finished {
            // 尝试等待进程退出（非阻塞）
            match handle.child.try_wait() {
                Ok(Some(status)) => {
                    handle.finished = true;
                    handle.exit_code = status.code();
                }
                Ok(None) => {
                    // 进程仍在运行
                }
                Err(e) => {
                    handle.finished = true;
                    let mut stderr = handle.stderr.lock().await;
                    stderr.push_str(&format!("\n[检查状态失败: {}]", e));
                }
            }
        }

        Ok(handle.to_info(id).await)
    }

    /// 列出所有后台进程
    ///
    /// 已完成且超过保留期限（60 秒）的进程会自动清理，避免内存泄漏。
    pub async fn list_background_processes(&self) -> Vec<BackgroundProcessInfo> {
        let mut processes = self.background_processes.lock().await;
        let mut result = Vec::new();

        // 收集所有需要检查的 ID
        let ids: Vec<u64> = processes.keys().cloned().collect();

        // 收集需要清理的已完成进程 ID
        let mut to_remove = Vec::new();

        for id in ids {
            if let Some(handle) = processes.get_mut(&id) {
                // 检查进程状态
                if !handle.finished {
                    match handle.child.try_wait() {
                        Ok(Some(status)) => {
                            handle.finished = true;
                            handle.exit_code = status.code();
                        }
                        Ok(None) => {}
                        Err(e) => {
                            handle.finished = true;
                            let mut stderr = handle.stderr.lock().await;
                            stderr.push_str(&format!("\n[检查状态失败: {}]", e));
                        }
                    }
                }
                // 已完成的进程，超过 60 秒后自动清理
                if handle.finished && handle.started_at.elapsed().as_secs() > 60 {
                    to_remove.push(id);
                } else {
                    result.push(handle.to_info(id).await);
                }
            }
        }

        // 清理过期进程
        for id in to_remove {
            processes.remove(&id);
        }

        result
    }

    /// 终止后台进程
    pub async fn kill_background_process(&self, id: u64) -> ToolResult<String> {
        let mut processes = self.background_processes.lock().await;
        let mut handle = processes
            .remove(&id)
            .ok_or_else(|| ToolError::Internal(format!("后台进程 {} 不存在", id)))?;

        if handle.finished {
            return Ok(format!("进程 {} 已结束（退出码: {:?}）", id, handle.exit_code));
        }

        // 终止进程
        handle.child.kill().await.map_err(|e| {
            ToolError::Internal(format!("终止进程 {} 失败: {}", id, e))
        })?;

        // 等待子进程退出，回收资源（防止僵尸进程）
        let _ = handle.child.wait().await;

        Ok(format!("已终止后台进程 {}", id))
    }

    /// 判断工具是否为写操作
    ///
    /// 写操作在执行前需要自动创建检查点。
    fn is_write_operation(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "write_file"
                | "edit_file"
                | "delete_file"
                | "apply_patch"
                | "hash_edit"
                | "run_command"
                | "create_directory"
                | "move_file"
                | "copy_file"
        )
    }

    /// 从工具参数中提取受影响的文件路径
    fn extract_affected_files(tool_name: &str, args: &serde_json::Value) -> Vec<String> {
        match tool_name {
            "write_file" | "edit_file" | "delete_file" => {
                args.get("file_path")
                    .and_then(|v| v.as_str())
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default()
            }
            "apply_patch" => {
                // apply_patch 的 operations 数组中每个操作都有 file_path
                args.get("operations")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|op| op.get("file_path").and_then(|v| v.as_str()).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            "hash_edit" => {
                // hash_edit 的 edits 数组中每个操作都有 file_path
                args.get("edits")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|op| op.get("file_path").and_then(|v| v.as_str()).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            "create_directory" => {
                args.get("path")
                    .and_then(|v| v.as_str())
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default()
            }
            "move_file" | "copy_file" => {
                let mut files = Vec::new();
                if let Some(src) = args.get("source").and_then(|v| v.as_str()) {
                    files.push(src.to_string());
                }
                if let Some(dst) = args.get("destination").and_then(|v| v.as_str()) {
                    files.push(dst.to_string());
                }
                files
            }
            "run_command" => {
                // 命令执行可能影响任何文件，无法确定具体文件
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

// =============================================================================
// 工具分发与执行
// =============================================================================

/// 根据工具名称分发到对应的执行函数
async fn match_tool_and_execute(
    tool_name: &str,
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "read_file" => execute_read_file(args, context).await,
        "write_file" => execute_write_file(args, context).await,
        "edit_file" => execute_edit_file(args, context).await,
        "delete_file" => execute_delete_file(args, context).await,
        "search_files" => execute_search_files(args, context).await,
        "search_content" => execute_search_content(args, context).await,
        "run_command" => execute_run_command(args, context).await,
        "apply_patch" => crate::patch::execute_apply_patch(args, context).await,
        "hash_edit" => crate::hashline::execute_hash_edit(args, context).await,
        "task" => execute_task(args, context).await,
        "git_diff" => execute_git_diff(args, context).await,
        "git_status" => execute_git_status(args, context).await,
        "web_search" => execute_web_search(args, context).await,
        "web_fetch" => execute_web_fetch(args, context).await,
        "list_ollama_models" => execute_list_ollama_models(args, context).await,
        "ask_user" => execute_ask_user(args, context).await,
        // ── 新增工具 ──
        "list_directory" => execute_list_directory(args, context).await,
        "create_directory" => execute_create_directory(args, context).await,
        "move_file" => execute_move_file(args, context).await,
        "copy_file" => execute_copy_file(args, context).await,
        "get_file_info" => execute_get_file_info(args, context).await,
        "read_file_lines" => execute_read_file_lines(args, context).await,
        "file_index" => execute_file_index(args, context).await,
        "git_log" => execute_git_log(args, context).await,
        "git_show" => execute_git_show(args, context).await,
        "git_branch" => execute_git_branch(args, context).await,
        "grep_search" => execute_grep_search(args, context).await,
        "symbol_search" => execute_symbol_search(args, context).await,
        "count_lines" => execute_count_lines(args, context).await,
        "repo_map" => execute_repo_map(args, context).await,
        "begin_edit_transaction" => execute_begin_edit_transaction(args, context).await,
        "commit_edit_transaction" => execute_commit_edit_transaction(args, context).await,
        "rollback_edit_transaction" => execute_rollback_edit_transaction(args, context).await,
        "list_edit_transactions" => execute_list_edit_transactions(args, context).await,
        "env_info" => execute_env_info(args, context).await,
        "list_processes" => execute_list_processes(args, context).await,
        "disk_usage" => execute_disk_usage(args, context).await,
        "todo_write" => execute_todo_write(args, context).await,
        "load_skill" => execute_load_skill(args, context).await,
        "file_watch" => execute_file_watch(args, context).await,
        "clipboard_read" => execute_clipboard_read(args, context).await,
        "clipboard_write" => execute_clipboard_write(args, context).await,
        "read_image" => execute_read_image(args, context).await,
        "code_review" => execute_code_review(args, context).await,
        _ => Err(ToolError::ExecutionFailed {
            tool: tool_name.to_string(),
            message: format!("工具 '{}' 尚未实现执行逻辑", tool_name),
        }),
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 规范化路径，解析 `.` 和 `..` 组件
fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !components.is_empty() {
                    components.pop();
                }
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// 解析文件路径，将相对路径解析为基于工作目录的绝对路径，
/// 并验证路径不会逃逸出工作目录（防止路径遍历攻击）
fn resolve_path(file_path: &str, context: &ToolContext) -> ToolResult<PathBuf> {
    let path = Path::new(file_path);

    // 拒绝绝对路径
    if path.is_absolute() {
        return Err(ToolError::PermissionDenied(format!(
            "不允许使用绝对路径: {}",
            file_path
        )));
    }

    // 拒绝路径遍历（.. 作为路径组件，而非文件名中的子串）
    if path.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(ToolError::PermissionDenied(format!(
            "路径遍历不允许: {}",
            file_path
        )));
    }

    // Windows 上额外检查反斜杠路径遍历和绝对路径
    #[cfg(target_os = "windows")]
    {
        let path_str = path.to_string_lossy();
        if path_str.contains("..\\") || path_str.contains("\\..") {
            return Err(ToolError::PermissionDenied(format!(
                "路径遍历不允许: {}",
                file_path
            )));
        }
        // 检查 Windows 绝对路径（C:\, D:\ 等）
        let bytes = path_str.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            return Err(ToolError::PermissionDenied(format!(
                "绝对路径不允许: {}",
                file_path
            )));
        }
    }

    let working_dir = PathBuf::from(&context.working_dir);
    let full_path = normalize_path(&working_dir.join(path));
    let root_normalized = normalize_path(&working_dir);

    // 验证解析后的路径仍在工作目录内
    if !full_path.starts_with(&root_normalized) {
        return Err(ToolError::PermissionDenied(format!(
            "路径超出项目范围: {}",
            file_path
        )));
    }

    // 检查受保护文件列表（防止 AI 读取 .env、.ssh 等敏感文件）
    let relative_to_root = full_path
        .strip_prefix(&root_normalized)
        .unwrap_or(&full_path)
        .to_string_lossy()
        .replace('\\', "/");
    for protected in &context.protected_files {
        let protected_normalized = protected.replace('\\', "/");
        let protected_trimmed = protected_normalized.trim_end_matches('/');
        if relative_to_root == protected_trimmed
            || relative_to_root.starts_with(&format!("{}/", protected_trimmed))
        {
            return Err(ToolError::PermissionDenied(format!(
                "访问受保护文件被拒绝: {}",
                file_path
            )));
        }
    }

    Ok(full_path)
}

/// 从 JSON 参数中获取字符串值
fn get_string_arg<'a>(args: &'a serde_json::Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: String::new(),
            message: format!("缺少必需的字符串参数: {}", key),
        })
}

/// 从 JSON 参数中获取可选字符串值
fn get_optional_string_arg<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

/// 从 JSON 参数中获取可选整数值
fn get_optional_u64_arg(args: &serde_json::Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| v.as_u64())
}

/// 从 JSON 参数中获取可选布尔值
fn get_optional_bool_arg(args: &serde_json::Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

/// 安全截断字符串到指定字节数，保证 UTF-8 边界安全
///
/// 如果截断位置在多字节 UTF-8 字符中间，会回退到最近的有效边界。
fn safe_truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    // 找到不超过 max_bytes 的最大有效 UTF-8 边界
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    &s[..boundary]
}

/// 智能截断：保留头部和尾部，中间用省略号标记
///
/// 保留 60% 头部 + 40% 尾部，确保既能看到输出开头又能看到结尾。
/// UTF-8 边界安全。
pub fn truncate_output_smart(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }

    // 保留 60% 头部 + 40% 尾部
    let head_size = (max_chars as f64 * 0.6) as usize;
    let tail_size = max_chars.saturating_sub(head_size);

    let head = safe_truncate(content, head_size);

    // 尾部：从末尾向前取 tail_size 字节，找到有效 UTF-8 边界
    let tail_start = content.len().saturating_sub(tail_size);
    let mut tail_boundary = tail_start;
    while tail_boundary < content.len() && !content.is_char_boundary(tail_boundary) {
        tail_boundary += 1;
    }
    let tail = &content[tail_boundary..];

    format!(
        "{}\n\n... [已截断 {} 字符] ...\n\n{}",
        head,
        content.len() - max_chars,
        tail
    )
}

/// 截断字符串预览，安全处理多字节字符
///
/// 用于变更摘要中预览原始/替换内容，避免过长输出。
fn truncate_str_preview(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

// =============================================================================
// 常见忽略目录（.gitignore 感知）
// =============================================================================

/// 常见的应忽略的目录
///
/// 搜索工具遍历目录时跳过这些目录，避免搜索
/// node_modules、target 等大型依赖目录。
const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".vscode",
    ".idea",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    ".cache",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".terraform",
    "venv",
    ".venv",
    "env",
    ".env",
    "coverage",
    ".coverage",
];

/// 判断目录名是否应被跳过
fn should_skip_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

/// 判断文件路径是否位于忽略目录中
///
/// 检查路径的各个组件，如果任一组件在忽略列表中则返回 true。
fn should_skip_path(path: &Path) -> bool {
    path.components().any(|comp| {
        if let std::path::Component::Normal(os_str) = comp {
            os_str.to_str().map(should_skip_dir).unwrap_or(false)
        } else {
            false
        }
    })
}

// =============================================================================
// ripgrep 检测与集成
// =============================================================================

/// 检查系统是否安装了 ripgrep
///
/// 优先使用系统安装的 rg 进行搜索，性能远超逐文件读取匹配。
fn has_ripgrep() -> bool {
    use std::sync::OnceLock;
    static RIPGREP_AVAILABLE: OnceLock<bool> = OnceLock::new();
    *RIPGREP_AVAILABLE.get_or_init(|| {
        std::process::Command::new("rg")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

// =============================================================================
// 内置工具执行函数
// =============================================================================

/// 执行 read_file：读取文件内容
///
/// 参数: file_path (必须), offset (可选), limit (可选)
async fn execute_read_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|e| ToolError::InvalidArguments {
        tool: "read_file".to_string(),
        message: e.to_string().replace("缺少必需的字符串参数: ", "缺少必需参数 file_path"),
    })?;

    // URI 虚拟文件系统拦截：skill://、pr://、issue://、agent://、rule://
    if let Some(uri_result) = crate::uri_resolver::try_resolve_uri(file_path, context).await {
        return uri_result;
    }

    let full_path = resolve_path(file_path, context)?;

    // 读取文件内容
    let content = tokio::fs::read_to_string(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    // 先截断到最大大小，避免大文件格式化行号时内存爆炸
    let (content, was_truncated) = if context.max_file_read_size > 0
        && content.len() > context.max_file_read_size
    {
        let truncated = safe_truncate(&content, context.max_file_read_size);
        (truncated.to_string(), true)
    } else {
        (content, false)
    };

    // 支持 offset/limit 按行读取
    let offset = get_optional_u64_arg(args, "offset").unwrap_or(0) as usize;
    let limit = get_optional_u64_arg(args, "limit");
    let with_hashes = get_optional_bool_arg(args, "with_hashes").unwrap_or(false);

    let result_content = if offset > 0 || limit.is_some() {
        let lines: Vec<&str> = content.lines().collect();
        let start = offset.min(lines.len());
        let end = match limit {
            Some(l) => (start + l as usize).min(lines.len()),
            None => lines.len(),
        };
        // 带行号输出
        if with_hashes {
            lines[start..end]
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let hash = crate::hashline::hash_line(line);
                    format!("{:>6}\t#{} | {}", start + i + 1, hash, line)
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            lines[start..end]
                .iter()
                .enumerate()
                .map(|(i, line)| format!("{:>6}\t{}", start + i + 1, line))
                .collect::<Vec<_>>()
                .join("\n")
        }
    } else {
        // 完整文件也带行号输出
        if with_hashes {
            content
                .lines()
                .enumerate()
                .map(|(i, line)| {
                    let hash = crate::hashline::hash_line(line);
                    format!("{:>6}\t#{} | {}", i + 1, hash, line)
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            content
                .lines()
                .enumerate()
                .map(|(i, line)| format!("{:>6}\t{}", i + 1, line))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };

    // 如果之前截断过，追加截断提示
    let result_content = if was_truncated {
        format!("{}\n\n[文件过大，已截断到 {} 字节]", result_content, context.max_file_read_size)
    } else {
        result_content
    };

    // 如果文件大于 1000 行，建议先使用 file_index 工具查看结构
    let line_count = content.lines().count();
    let result_content = if line_count > 1000 {
        format!(
            "{}\n\n[提示] 文件共 {} 行，建议使用 file_index 工具查看结构后再读取具体行范围。",
            result_content, line_count
        )
    } else {
        result_content
    };

    Ok(ToolExecutionResult::success("read_file", result_content))
}

/// 执行 write_file：写入文件内容
///
/// 参数: file_path (必须), content (必须)
async fn execute_write_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "write_file".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;
    let content = get_string_arg(args, "content").map_err(|_| ToolError::InvalidArguments {
        tool: "write_file".to_string(),
        message: "缺少必需参数 content".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    // 自动创建父目录
    if let Some(parent) = full_path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "write_file".to_string(),
                message: format!("创建目录 '{}' 失败: {}", parent.display(), e),
            }
        })?;
    }

    // 写入文件
    tokio::fs::write(&full_path, content).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "write_file".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "write_file",
        format!("成功写入文件: {}", full_path.display()),
    ))
}

/// 执行 edit_file：编辑文件（查找替换）
///
/// 参数: file_path (必须), old_str (必须), new_str (必须), start_line (可选)
/// old_str 必须唯一匹配，否则报错
/// 精确匹配失败时尝试缩进无关的模糊匹配
async fn execute_edit_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "edit_file".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;
    let old_str = get_string_arg(args, "old_str").map_err(|_| ToolError::InvalidArguments {
        tool: "edit_file".to_string(),
        message: "缺少必需参数 old_str".to_string(),
    })?;

    // 检查 old_str 是否为空字符串
    if old_str.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: "old_str 不能为空字符串。如果要插入内容，请使用 write_file 工具或在指定位置后插入。".to_string(),
        });
    }

    let new_str = get_string_arg(args, "new_str").map_err(|_| ToolError::InvalidArguments {
        tool: "edit_file".to_string(),
        message: "缺少必需参数 new_str".to_string(),
    })?;

    let start_line = get_optional_u64_arg(args, "start_line");

    let full_path = resolve_path(file_path, context)?;

    // 读取文件内容
    let content = tokio::fs::read_to_string(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "edit_file".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    // 查找 old_str 的匹配次数
    let match_count = content.matches(old_str).count();

    if match_count == 1 {
        // 精确匹配唯一，直接替换
        let new_content = content.replacen(old_str, new_str, 1);
        write_edit_file(&full_path, &new_content)?;
    } else if match_count > 1 {
        // 多处精确匹配，尝试用 start_line 缩小范围
        if let Some(start) = start_line {
            let start = start as usize;
            let lines: Vec<&str> = content.lines().collect();
            let search_start = start.saturating_sub(5);
            let search_end = (start + 5).min(lines.len());

            // 计算各行起始字节偏移，避免 lines().join("\n") 剥离 \r\n 行尾导致位置偏移
            let mut line_byte_starts: Vec<usize> = vec![0];
            for (byte_idx, b) in content.bytes().enumerate() {
                if b == b'\n' {
                    line_byte_starts.push(byte_idx + 1);
                }
            }
            let range_start_byte = line_byte_starts
                .get(search_start)
                .copied()
                .unwrap_or(content.len());
            let range_end_byte = line_byte_starts
                .get(search_end)
                .copied()
                .unwrap_or(content.len());

            // 直接在原始内容切片中搜索，保留 \r\n 行尾以正确计算字节位置
            let range_content = &content[range_start_byte..range_end_byte];
            let range_match_count = range_content.matches(old_str).count();

            if range_match_count == 1 {
                // 在范围内找到唯一匹配，定位到原始内容中替换
                let range_pos = range_content.find(old_str).unwrap();
                let original_pos = range_start_byte + range_pos;

                let mut new_content = content.clone();
                new_content.replace_range(original_pos..original_pos + old_str.len(), new_str);
                write_edit_file(&full_path, &new_content)?;
            } else {
                return Err(ToolError::ExecutionFailed {
                    tool: "edit_file".to_string(),
                    message: format!(
                        "在文件 '{}' 中找到 {} 处匹配，在指定行号 {} 附近找到 {} 处匹配，old_str 必须唯一匹配",
                        full_path.display(), match_count, start, range_match_count
                    ),
                });
            }
        } else {
            return Err(ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: format!(
                    "在文件 '{}' 中找到 {} 处匹配，old_str 必须唯一匹配。可以提供 start_line 参数缩小搜索范围",
                    full_path.display(),
                    match_count
                ),
            });
        }
    } else {
        // 精确匹配失败，尝试缩进无关的模糊匹配
        let normalized_old = normalize_whitespace(old_str);
        let normalized_content = normalize_whitespace(&content);
        let fuzzy_count = normalized_content.matches(&normalized_old).count();

        if fuzzy_count == 1 {
            // 找到唯一模糊匹配，定位到原始内容中替换
            let fuzzy_pos = normalized_content.find(&normalized_old).unwrap();
            // 将模糊匹配的位置映射回原始内容
            let (original_start, original_end) =
                map_fuzzy_pos_to_original(&content, &normalized_content, fuzzy_pos, &normalized_old);

            warn!("精确匹配失败，使用缩进无关匹配");
            let mut new_content = content.clone();
            new_content.replace_range(original_start..original_end, new_str);
            write_edit_file(&full_path, &new_content)?;
        } else if fuzzy_count > 1 {
            return Err(ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: format!(
                    "缩进无关匹配找到 {} 处，请提供更多上下文或使用 start_line 参数",
                    fuzzy_count
                ),
            });
        } else {
            // 精确和模糊匹配都失败，返回附近行内容帮助模型修正
            let mut hint = "未找到匹配内容。文件前 10 行:\n".to_string();
            for (i, line) in content.lines().take(10).enumerate() {
                hint.push_str(&format!("{:>6}\t{}\n", i + 1, line));
            }
            if let Some(start) = start_line {
                let start = start as usize;
                hint.push_str(&format!("\n第 {} 行附近:\n", start));
                for (i, line) in content.lines().skip(start.saturating_sub(3)).take(7).enumerate() {
                    hint.push_str(&format!("{:>6}\t{}\n", start.saturating_sub(3) + i + 1, line));
                }
            }
            return Err(ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: hint,
            });
        }
    }

    // 生成变更摘要，帮助模型确认修改是否正确
    let old_preview = truncate_str_preview(old_str, 200);
    let new_preview = truncate_str_preview(new_str, 200);
    let summary = format!(
        "文件: {}\n替换: 1 处\n原始: {} 字符 → 替换: {} 字符\n\n--- 原始内容 ---\n{}\n--- 替换内容 ---\n{}",
        full_path.display(),
        old_str.len(),
        new_str.len(),
        old_preview,
        new_preview
    );

    Ok(ToolExecutionResult::success("edit_file", summary))
}

/// 写入编辑后的文件内容
fn write_edit_file(full_path: &Path, new_content: &str) -> ToolResult<()> {
    std::fs::write(full_path, new_content).map_err(|e| ToolError::ExecutionFailed {
        tool: "edit_file".to_string(),
        message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
    })
}

/// 规范化空白：去除每行首尾空白，用单个换行连接
fn normalize_whitespace(s: &str) -> String {
    s.lines()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 将模糊匹配的位置映射回原始内容
///
/// 通过逐字符映射，将规范化内容中的字节位置转换为原始内容中的字节位置。
/// 注意：fuzzy_pos 和返回值均为字节位置（用于 str::find / replace_range），
/// 不是字符索引，避免非 ASCII 内容下字节/字符位置混用导致越界。
fn map_fuzzy_pos_to_original(
    original: &str,
    normalized: &str,
    fuzzy_pos: usize,
    normalized_old: &str,
) -> (usize, usize) {
    // 构建规范化字节位置 -> 原始字节位置 的映射
    let mut norm_to_orig: Vec<(usize, usize)> = Vec::new();
    let mut orig_iter = original.char_indices().peekable();
    let mut norm_iter = normalized.char_indices().peekable();

    while let (Some(&(orig_byte, orig_ch)), Some(&(norm_byte, norm_ch))) =
        (orig_iter.peek(), norm_iter.peek())
    {
        if orig_ch == '\n' {
            // 原始内容中的换行，检查规范化内容是否也是换行
            if norm_ch == '\n' {
                norm_to_orig.push((norm_byte, orig_byte));
                orig_iter.next();
                norm_iter.next();
            } else {
                // 原始有换行但规范化没有（行首空白被 trim 了）
                orig_iter.next();
            }
        } else if orig_ch.is_whitespace() {
            // 跳过原始内容中的行首空白
            orig_iter.next();
        } else if orig_ch == norm_ch {
            norm_to_orig.push((norm_byte, orig_byte));
            orig_iter.next();
            norm_iter.next();
        } else {
            // 字符不匹配，推进规范化索引
            norm_iter.next();
        }
    }

    // 找到 fuzzy_pos（规范化字节位置）对应的原始字节位置
    let original_start = norm_to_orig
        .iter()
        .find(|&&(ni, _)| ni == fuzzy_pos)
        .map(|&(_, oi)| oi)
        .unwrap_or(0);

    let fuzzy_end = fuzzy_pos + normalized_old.len();
    let original_end = norm_to_orig
        .iter()
        .find(|&&(ni, _)| ni >= fuzzy_end)
        .map(|&(_, oi)| oi)
        .unwrap_or_else(|| original.len());

    (original_start, original_end)
}

/// 执行 delete_file：删除文件
///
/// 参数: file_path (必须)
async fn execute_delete_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "delete_file".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    tokio::fs::remove_file(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "delete_file".to_string(),
            message: format!("删除文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "delete_file",
        format!("成功删除文件: {}", full_path.display()),
    ))
}

/// 执行 search_files：按 glob 模式搜索文件
///
/// 参数: pattern (必须), path (可选，默认当前目录)
async fn execute_search_files(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let pattern = get_string_arg(args, "pattern").map_err(|_| ToolError::InvalidArguments {
        tool: "search_files".to_string(),
        message: "缺少必需参数 pattern".to_string(),
    })?;

    let search_dir = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    // 构建完整的 glob 模式路径（glob crate 内部使用 / 分隔，不依赖平台）
    let full_pattern = if Path::new(&pattern).is_absolute() {
        pattern.replace('\\', "/")
    } else {
        let dir_str = search_dir.to_string_lossy().replace('\\', "/");
        format!("{}/{}", dir_str, pattern)
    };

    // 使用 glob crate 搜索
    let mut matched_files = Vec::new();
    match glob::glob(&full_pattern) {
        Ok(paths) => {
            for entry in paths {
                match entry {
                    Ok(path) => {
                        matched_files.push(path.to_string_lossy().to_string());
                    }
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "search_files".to_string(),
                message: format!("无效的 glob 模式 '{}': {}", pattern, e),
            });
        }
    }

    let count = matched_files.len();
    let result = if matched_files.is_empty() {
        format!("未找到匹配 '{}' 的文件", pattern)
    } else {
        format!(
            "找到 {} 个匹配文件:\n{}",
            count,
            matched_files.join("\n")
        )
    };

    Ok(ToolExecutionResult::success("search_files", result))
}

/// 执行 search_content：搜索文件内容
///
/// 参数: pattern (必须), path (可选), glob (可选)
/// 递归搜索目录中的文件内容，支持简单字符串匹配。
/// 优先使用系统安装的 ripgrep (rg)，不可用时降级为逐文件匹配。
async fn execute_search_content(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let pattern = get_string_arg(args, "pattern").map_err(|_| ToolError::InvalidArguments {
        tool: "search_content".to_string(),
        message: "缺少必需参数 pattern".to_string(),
    })?;

    let search_dir = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    // 优先使用 ripgrep
    if has_ripgrep() {
        return execute_search_content_with_ripgrep(pattern, &search_dir, args).await;
    }

    // 降级为逐文件匹配
    execute_search_content_fallback(pattern, &search_dir, args, context).await
}

/// 使用 ripgrep 执行纯字符串搜索
async fn execute_search_content_with_ripgrep(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
) -> ToolResult<ToolExecutionResult> {
    let file_glob = get_optional_string_arg(args, "glob");

    let mut cmd = tokio::process::Command::new("rg");
    cmd.arg("--line-number")
       .arg("--color=never")
       .arg("--max-count=50")      // 每个文件最多 50 条匹配
       .arg("--max-filesize=10M")   // 跳过大文件
       .arg("--fixed-strings")      // 纯字符串搜索，非正则
       .arg("-e")
       .arg(pattern);

    // 如果指定了 glob 过滤，添加文件类型过滤
    if let Some(glob_pattern) = file_glob {
        // rg 的 --glob 参数不支持 **/* 格式，需要转换
        // 只在 glob 模式不是 **/* 时添加过滤
        if glob_pattern != "**/*" && !glob_pattern.is_empty() {
            cmd.arg("--glob").arg(glob_pattern);
        }
    }

    cmd.arg(search_dir);

    let output = cmd.output().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "search_content".to_string(),
        message: format!("执行 ripgrep 失败: {}", e),
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout);

    let result = if stdout.is_empty() {
        format!("未找到包含 '{}' 的内容", pattern)
    } else {
        // 限制输出行数
        let lines: Vec<&str> = stdout.lines().take(100).collect();
        let count = lines.len();
        format!("找到匹配内容 (显示前 {} 行):\n{}", count, lines.join("\n"))
    };

    Ok(ToolExecutionResult::success("search_content", truncate_output_smart(&result, 50000)))
}

/// 降级方案：逐文件读取匹配（无 ripgrep 时使用）
async fn execute_search_content_fallback(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_glob = get_optional_string_arg(args, "glob").unwrap_or("**/*");

    // 构建 glob 模式用于筛选文件
    let full_glob = if Path::new(file_glob).is_absolute() {
        file_glob.replace('\\', "/")
    } else {
        let dir_str = search_dir.to_string_lossy().replace('\\', "/");
        format!("{}/{}", dir_str, file_glob)
    };

    let mut results = Vec::new();

    match glob::glob(&full_glob) {
        Ok(paths) => {
            for entry in paths {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                        continue;
                    }
                };

                // 只搜索文件，跳过目录
                if !entry.is_file() {
                    continue;
                }

                // 跳过忽略目录中的文件
                if should_skip_path(&entry) {
                    continue;
                }

                // 尝试读取文件内容
                let file_content = match tokio::fs::read_to_string(&entry).await {
                    Ok(c) => c,
                    Err(_) => continue, // 跳过无法读取的文件（二进制文件等）
                };

                // 逐行搜索匹配
                for (line_num, line) in file_content.lines().enumerate() {
                    if line.contains(pattern) {
                        let file_path_str = entry.to_string_lossy().to_string();
                        results.push(format!("{}:{}: {}", file_path_str, line_num + 1, line));
                    }
                }
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "search_content".to_string(),
                message: format!("无效的 glob 模式 '{}': {}", file_glob, e),
            });
        }
    }

    let count = results.len();
    let result = if results.is_empty() {
        format!("未找到包含 '{}' 的内容", pattern)
    } else {
        format!(
            "找到 {} 处匹配:\n{}",
            count,
            results.join("\n")
        )
    };

    Ok(ToolExecutionResult::success("search_content", result))
}

// =============================================================================
// 危险命令黑名单
// =============================================================================

/// 危险命令黑名单
///
/// 包含可能对系统造成严重破坏的命令模式。
/// 注意：`format` 只匹配独立命令，不匹配 `rustfmt` 等安全命令。
const DANGEROUS_COMMANDS: &[&str] = &[
    "rm -rf /",
    "rm -rf /*",
    "rm -rf ~",
    "rm -rf ~/*",
    "rm -r -f /",
    "rm -r -f ~",
    "rm -rf $home",
    "rm -rf $home/",
    "del /s /q C:\\",
    "format ",
    "shutdown",
    "reboot",
    "mkfs",
    "dd if=",
    ":(){ :|:& };:",
    "chmod -R 777 /",
    "chown -R",
    "find / -delete",
    "mv / /dev/null",
    "> /dev/sda",
    "dd of=/dev/sda",
];

/// 检查命令是否危险
///
/// 通过黑名单匹配和模式匹配检测危险命令。
/// 故意避免误杀安全命令（如 `rustfmt` 不匹配 `format`）。
fn is_dangerous_command(command: &str) -> bool {
    let cmd_lower = command.to_lowercase();
    let cmd_trimmed = cmd_lower.trim();

    // 精确匹配黑名单
    for dangerous in DANGEROUS_COMMANDS {
        if cmd_trimmed.contains(&dangerous.to_lowercase()) {
            return true;
        }
    }

    // 模式匹配：管道到 shell（含变体）
    if cmd_trimmed.contains("| sh") || cmd_trimmed.contains("| bash") || cmd_trimmed.contains("| zsh")
        || cmd_trimmed.contains("|/bin/sh") || cmd_trimmed.contains("|/bin/bash")
        || cmd_trimmed.contains("| sh -") || cmd_trimmed.contains("| bash -")
        || cmd_trimmed.contains("| env bash") || cmd_trimmed.contains("| env sh")
    {
        return true;
    }

    // 模式匹配：重定向到关键系统文件
    if cmd_trimmed.contains("> /etc/") || cmd_trimmed.contains(">> /etc/")
        || cmd_trimmed.contains("> /boot/") || cmd_trimmed.contains(">> /boot/")
        || cmd_trimmed.contains("> /proc/") || cmd_trimmed.contains(">> /proc/")
        || cmd_trimmed.contains("> /sys/") || cmd_trimmed.contains(">> /sys/")
    {
        return true;
    }

    // 模式匹配：curl/wget 管道到 shell（远程代码执行）
    if (cmd_trimmed.contains("curl") || cmd_trimmed.contains("wget"))
        && (cmd_trimmed.contains("| sh") || cmd_trimmed.contains("| bash")
            || cmd_trimmed.contains("|/bin/sh") || cmd_trimmed.contains("|/bin/bash"))
    {
        return true;
    }

    // 模式匹配：fork 炸弹变体
    if cmd_trimmed.contains(":(){") || cmd_trimmed.contains(": () {") {
        return true;
    }

    false
}

/// 执行 run_command：执行 shell 命令
///
/// 参数: command (必须), cwd (可选), timeout_ms (可选), stream (可选，默认 true)
///
/// 当 OS 级沙箱启用时，使用沙箱执行命令以实现 OS 级隔离；
/// 否则使用常规的 shell 命令执行。
///
/// 当 context.output_callback 可用时，使用流式输出模式（spawn + 逐行读取），
/// 实时将 stdout/stderr 行通过回调发送；否则使用原来的 cmd.output() 等待全部输出。
async fn execute_run_command(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let command = get_string_arg(args, "command").map_err(|_| ToolError::InvalidArguments {
        tool: "run_command".to_string(),
        message: "缺少必需参数 command".to_string(),
    })?;

    // 检查命令白名单
    if let Some(allowed) = &context.allowed_commands {
        let cmd_first = command.split_whitespace().next().unwrap_or(command);
        let is_allowed = allowed.iter().any(|pattern| {
            // 支持简单通配符 * 和 ?
            if pattern.contains('*') || pattern.contains('?') {
                let regex_pattern = pattern.replace("*", ".*").replace("?", ".");
                regex::Regex::new(&regex_pattern).is_ok_and(|re| re.is_match(cmd_first))
            } else {
                pattern == cmd_first
            }
        });
        if !is_allowed {
            return Ok(ToolExecutionResult::failure(
                "run_command",
                format!(
                    "命令 '{}' 不在白名单中。允许的命令: {:?}",
                    cmd_first, context.allowed_commands
                ),
            ));
        }
    }

    // 检查危险命令黑名单
    if is_dangerous_command(command) {
        return Ok(ToolExecutionResult::failure(
            "run_command",
            format!("危险命令被阻止: {}", command),
        ));
    }

    let cwd = get_optional_string_arg(args, "cwd")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    let timeout_ms = get_optional_u64_arg(args, "timeout_ms").unwrap_or(context.timeout_ms);

    // 是否启用流式输出（默认 true，且需要 output_callback 可用）
    let stream_output = args
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    // 检查是否启用 OS 级沙箱
    if let Some(ref os_sandbox_config) = context.os_sandbox_config {
        if os_sandbox_config.enabled {
            tracing::info!("OS 沙箱已启用，使用沙箱执行命令");
            // 将完整命令通过 shell 执行
            let (shell, shell_arg) = if cfg!(target_os = "windows") {
                ("cmd", vec!["/C".to_string(), command.to_string()])
            } else {
                ("sh", vec!["-c".to_string(), command.to_string()])
            };

            let shell_args: Vec<&str> = shell_arg.iter().map(|s| s.as_str()).collect();

            let output = cncoder_sandbox::os_sandbox::execute_in_sandbox(
                os_sandbox_config,
                shell,
                &shell_args,
                &cwd,
            )
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "run_command".to_string(),
                message: format!("OS 沙箱执行失败: {}", e),
            })?;

            let result_content = if output.exit_code == Some(0) {
                if output.stderr.is_empty() {
                    output.stdout
                } else {
                    format!("{}\n[stderr] {}", output.stdout, output.stderr)
                }
            } else if output.timed_out {
                "命令在 OS 沙箱中超时".to_string()
            } else {
                format!(
                    "命令退出码: {}\n[stdout] {}\n[stderr] {}",
                    output.exit_code.unwrap_or(-1),
                    output.stdout,
                    output.stderr
                )
            };

            return Ok(ToolExecutionResult::success("run_command", result_content));
        }
    }

    // 常规执行（无 OS 沙箱）
    // 优先使用沙箱配置的命令超时
    let effective_timeout = if context.command_timeout_secs > 0 {
        std::time::Duration::from_secs(context.command_timeout_secs)
    } else {
        std::time::Duration::from_millis(timeout_ms)
    };

    // 根据操作系统选择 shell
    let (shell, shell_arg) = if cfg!(target_os = "windows") {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };

    // 如果有流式输出回调且 stream_output 为 true，使用流式模式
    if stream_output && context.output_callback.is_some() {
        return execute_run_command_streaming(command, &cwd, effective_timeout, shell, shell_arg, context).await;
    }

    // 非流式模式：使用原来的 cmd.output() 等待全部输出
    let mut cmd = tokio::process::Command::new(shell);
    cmd.arg(shell_arg)
        .arg(command)
        .current_dir(&cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    // 执行命令，带超时控制
    let output = tokio::time::timeout(
        effective_timeout,
        cmd.output(),
    )
    .await
    .map_err(|_| ToolError::TimeoutError(format!(
        "命令执行超时 ({:?}): {}", effective_timeout, command
    )))?
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: format!("执行命令失败: {}", e),
    })?;

    let stdout = truncate_output_smart(&String::from_utf8_lossy(&output.stdout), 50000);
    let stderr = truncate_output_smart(&String::from_utf8_lossy(&output.stderr), 10000);
    let exit_code = output.status.code().unwrap_or(-1);

    let result_content = if output.status.success() {
        if stderr.is_empty() {
            stdout
        } else {
            format!("{}\n[stderr] {}", stdout, stderr)
        }
    } else {
        format!(
            "命令退出码: {}\n[stdout] {}\n[stderr] {}",
            exit_code, stdout, stderr
        )
    };

    // 即使命令执行失败（非零退出码），也返回成功的结果，将错误信息包含在内容中
    Ok(ToolExecutionResult::success("run_command", result_content))
}

/// 流式执行命令：使用 spawn + 逐行读取，实时通过回调发送输出
async fn execute_run_command_streaming(
    command: &str,
    cwd: &Path,
    effective_timeout: std::time::Duration,
    shell: &str,
    shell_arg: &str,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let mut cmd = tokio::process::Command::new(shell);
    cmd.arg(shell_arg)
        .arg(command)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    // 启动进程
    let mut child = cmd.spawn().map_err(|e| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: format!("启动命令失败: {}", e),
    })?;

    let stdout = child.stdout.take().ok_or_else(|| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: "无法获取 stdout 管道".to_string(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: "无法获取 stderr 管道".to_string(),
    })?;

    // 使用 BufReader 逐行读取
    let stdout_reader = tokio::io::BufReader::new(stdout);
    let stderr_reader = tokio::io::BufReader::new(stderr);

    let mut stdout_lines = stdout_reader.lines();
    let mut stderr_lines = stderr_reader.lines();

    let mut stdout_content = String::new();
    let mut stderr_content = String::new();

    let callback = context.output_callback.as_ref();

    // 带超时的并发读取
    let read_result = tokio::time::timeout(effective_timeout, async {
        let mut stdout_done = false;
        let mut stderr_done = false;
        loop {
            tokio::select! {
                result = stdout_lines.next_line(), if !stdout_done => {
                    match result {
                        Ok(Some(text)) => {
                            stdout_content.push_str(&text);
                            stdout_content.push('\n');
                            // 通过回调发送流式输出
                            if let Some(cb) = callback {
                                cb("stdout", &text);
                            }
                        }
                        Ok(None) | Err(_) => {
                            // stdout 已结束
                            stdout_done = true;
                        }
                    }
                }
                result = stderr_lines.next_line(), if !stderr_done => {
                    match result {
                        Ok(Some(text)) => {
                            stderr_content.push_str(&text);
                            stderr_content.push('\n');
                            // 通过回调发送流式输出
                            if let Some(cb) = callback {
                                cb("stderr", &text);
                            }
                        }
                        Ok(None) | Err(_) => {
                            // stderr 已结束
                            stderr_done = true;
                        }
                    }
                }
            }
            // 两个流都读完则退出循环
            if stdout_done && stderr_done {
                break;
            }
        }
    }).await;

    // 超时时先 kill 进程，再等待退出（最多 3 秒）
    if read_result.is_err() {
        warn!(
            "run_command: 命令读取超时（{:?}），正在 kill 进程",
            effective_timeout
        );
        let _ = child.start_kill();
        // 等待进程退出，最多 3 秒，避免无限阻塞
        let kill_wait = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            child.wait(),
        ).await;
        match &kill_wait {
            Ok(Ok(status)) => {
                warn!(
                    "run_command: 超时后进程已退出，退出码: {:?}",
                    status.code()
                );
            }
            Ok(Err(e)) => {
                warn!("run_command: 超时后等待进程退出失败: {}", e);
            }
            Err(_) => {
                warn!("run_command: 超时后等待进程退出也超时（3秒），进程可能成为孤儿进程");
            }
        }

        let stdout_truncated = truncate_output_smart(&stdout_content, 25000);
        let stderr_truncated = truncate_output_smart(&stderr_content, 10000);

        return Ok(ToolExecutionResult::failure(
            "run_command",
            format!(
                "命令超时（{:?}），已终止\n\n{}\n{}",
                effective_timeout, stdout_truncated, stderr_truncated
            ),
        ));
    }

    // 正常等待进程退出，加超时防止守护进程等场景无限阻塞
    debug!("run_command: 输出流读取完毕，等待进程退出（5秒超时）");
    let exit_status = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        child.wait(),
    ).await;

    let exit_code = match exit_status {
        Ok(Ok(status)) => {
            debug!("run_command: 进程正常退出，退出码: {:?}", status.code());
            status.code().unwrap_or(-1)
        }
        Ok(Err(e)) => {
            warn!("run_command: 等待进程退出时发生 IO 错误: {}", e);
            -1
        }
        Err(_) => {
            // 等待超时，强制 kill
            warn!("run_command: 等待进程退出超时（5秒），进程可能是守护进程，正在强制 kill");
            let _ = child.start_kill();
            let kill_wait = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                child.wait(),
            ).await;
            match &kill_wait {
                Ok(Ok(status)) => {
                    warn!("run_command: 强制 kill 后进程已退出，退出码: {:?}", status.code());
                }
                Ok(Err(e)) => {
                    warn!("run_command: 强制 kill 后等待进程退出失败: {}", e);
                }
                Err(_) => {
                    warn!("run_command: 强制 kill 后等待进程退出也超时（3秒），进程可能成为孤儿进程");
                }
            }
            -1
        }
    };

    // 截断输出
    let stdout_truncated = truncate_output_smart(&stdout_content, 50000);
    let stderr_truncated = truncate_output_smart(&stderr_content, 10000);

    let result_content = if exit_code == 0 {
        if stderr_truncated.is_empty() {
            stdout_truncated
        } else {
            format!("{}\n[stderr] {}", stdout_truncated, stderr_truncated)
        }
    } else {
        format!(
            "命令退出码: {}\n[stdout] {}\n[stderr] {}",
            exit_code, stdout_truncated, stderr_truncated
        )
    };

    // 即使命令执行失败（非零退出码），也返回成功的结果，将错误信息包含在内容中
    Ok(ToolExecutionResult::success("run_command", result_content))
}

/// 执行 task：启动子代理执行任务
///
/// 参数: description (必须), prompt (必须), agent_type (可选，默认 general)
///
/// 注意：此工具的完整执行逻辑在 cncoder-core 的 AgentLoop 中处理，
/// 因为需要访问 SubagentManager。此处仅作为工具注册的占位实现，
/// 实际调用时由 AgentLoop 拦截并委托给 SubagentManager。
async fn execute_task(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // 验证必需参数是否存在（即使占位实现也需要验证参数）
    let _description = get_string_arg(args, "description").map_err(|_| ToolError::InvalidArguments {
        tool: "task".to_string(),
        message: "缺少必需参数 description".to_string(),
    })?;
    let _prompt = get_string_arg(args, "prompt").map_err(|_| ToolError::InvalidArguments {
        tool: "task".to_string(),
        message: "缺少必需参数 prompt".to_string(),
    })?;
    let _agent_type = get_optional_string_arg(args, "agent_type").unwrap_or("general");

    // 占位实现：返回失败信息，实际执行由 cncoder-core 的 AgentLoop 拦截处理
    Ok(ToolExecutionResult::failure(
        "task",
        "子代理管理器未初始化，task 工具不可用。请在配置中启用子代理功能。".to_string(),
    ))
}

/// 执行 git_diff：执行 git diff 命令
///
/// 参数: args (可选，传递给 git diff 的额外参数)
async fn execute_git_diff(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let diff_args = get_optional_string_arg(args, "args").unwrap_or("");
    let output = tokio::process::Command::new("git")
        .args(["diff"])
        .arg(diff_args)
        .current_dir(&context.working_dir)
        .output()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "git_diff".to_string(),
            message: format!("执行 git diff 失败: {}", e),
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !stderr.is_empty() {
        Ok(ToolExecutionResult::failure(
            "git_diff",
            format!("git diff 错误: {}", stderr.trim()),
        ))
    } else {
        let result = if stdout.is_empty() {
            "没有差异".to_string()
        } else {
            truncate_output_smart(&stdout, 50000)
        };
        Ok(ToolExecutionResult::success("git_diff", result))
    }
}

/// 执行 git_status：执行 git status 命令
///
/// 无必需参数
async fn execute_git_status(
    _args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let output = tokio::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&context.working_dir)
        .output()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "git_status".to_string(),
            message: format!("执行 git status 失败: {}", e),
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(ToolExecutionResult::success("git_status", stdout.to_string()))
}

/// 执行 web_search：Web 搜索（简化实现）
///
/// 参数: query (必须)
async fn execute_web_search(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let query = get_string_arg(args, "query").map_err(|_| ToolError::InvalidArguments {
        tool: "web_search".to_string(),
        message: "缺少必需参数 query".to_string(),
    })?;
    // 简化实现：返回失败提示，避免 success: true 误导模型
    Ok(ToolExecutionResult::failure(
        "web_search",
        format!("Web 搜索功能需要配置搜索 API（如 Google/Bing）。查询: {}", query),
    ))
}

/// 执行 web_fetch：获取网页内容并按指定格式输出
///
/// 参数:
///   - url (必须): 网页 URL
///   - format (可选, 默认 markdown): 输出格式 markdown/text/raw
///   - max_length (可选, 默认 50000): 最大字符数
async fn execute_web_fetch(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let url = get_string_arg(args, "url").map_err(|_| ToolError::InvalidArguments {
        tool: "web_fetch".to_string(),
        message: "缺少必需参数 url".to_string(),
    })?;

    let format = args
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("markdown");
    let max_length = args
        .get("max_length")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(50_000);

    // SSRF 防护：校验 URL 协议和目标地址
    let parsed = reqwest::Url::parse(url).map_err(|e| ToolError::InvalidArguments {
        tool: "web_fetch".to_string(),
        message: format!("无效的 URL: {}", e),
    })?;

    // 仅允许 http/https 协议
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ToolError::InvalidArguments {
            tool: "web_fetch".to_string(),
            message: format!("不允许的协议 '{}'，仅支持 http/https", parsed.scheme()),
        });
    }

    // 阻止访问内网地址和云元数据端点
    if let Some(host) = parsed.host_str() {
        if is_internal_address(host) {
            return Err(ToolError::InvalidArguments {
                tool: "web_fetch".to_string(),
                message: format!("出于安全考虑，不允许访问内网地址: {}", host),
            });
        }
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "web_fetch".to_string(),
            message: format!("创建 HTTP 客户端失败: {}", e),
        })?;
    let response = client.get(url).send().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "web_fetch".to_string(),
        message: format!("请求失败: {}", e),
    })?;

    // 检查重定向（3xx）：返回提示而非跟随，保持安全策略
    let status = response.status();
    if status.is_redirection() {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        return Ok(ToolExecutionResult::success(
            "web_fetch",
            format!(
                "重定向 {} → {}（出于安全策略不自动跟随，请显式提供新 URL）",
                status.as_u16(),
                location
            ),
        ));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let content = response.text().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "web_fetch".to_string(),
        message: format!("读取响应失败: {}", e),
    })?;

    // 按格式处理内容
    let processed = match format {
        "raw" => content,
        "text" => html_to_text(&content),
        "markdown" | _ => {
            // 仅当响应声明为 HTML 时才做 Markdown 转换；否则退化为 text
            if content_type.contains("html") {
                html_to_markdown(&content)
            } else {
                html_to_text(&content)
            }
        }
    };

    Ok(ToolExecutionResult::success(
        "web_fetch",
        truncate_output_smart(&processed, max_length),
    ))
}

/// 执行 list_ollama_models：探测本地 Ollama 服务并列出已安装模型
///
/// 参数:
///   - base_url (可选, 默认 http://localhost:11434): Ollama 根地址
async fn execute_list_ollama_models(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let base_url = args
        .get("base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("http://localhost:11434");

    // SSRF 防护：仅允许 localhost 或 127.0.0.1 主机
    if let Ok(parsed) = reqwest::Url::parse(base_url) {
        if let Some(host) = parsed.host_str() {
            if host != "localhost" && host != "127.0.0.1" && host != "::1" {
                return Err(ToolError::InvalidArguments {
                    tool: "list_ollama_models".to_string(),
                    message: format!(
                        "出于安全考虑，仅允许访问 localhost，当前主机: {}",
                        host
                    ),
                });
            }
        }
    }

    let caps = cncoder_models::provider::detect_ollama_capabilities(base_url).await;

    if !caps.available {
        return Ok(ToolExecutionResult::success(
            "list_ollama_models",
            format!(
                "Ollama 服务在 {} 不可达。请确认 Ollama 已安装并运行（ollama serve）。",
                base_url
            ),
        ));
    }

    let mut lines = Vec::new();
    lines.push(format!(
        "Ollama 服务可达（版本: {}）",
        caps.version.as_deref().unwrap_or("未知")
    ));
    lines.push(format!("已安装模型数: {}", caps.models.len()));
    lines.push(format!("检测到视觉模型: {}", caps.has_vision_model));
    lines.push(String::new());
    lines.push("模型列表:".to_string());

    if caps.models.is_empty() {
        lines.push("  (无)".to_string());
    } else {
        for m in &caps.models {
            let size_mb = m.size / (1024 * 1024);
            lines.push(format!(
                "  - {} ({} MB, 参数量: {}, 量化: {})",
                m.name,
                size_mb,
                m.parameter_size.as_deref().unwrap_or("?"),
                m.quantization_level.as_deref().unwrap_or("?"),
            ));
        }
    }

    Ok(ToolExecutionResult::success(
        "list_ollama_models",
        lines.join("\n"),
    ))
}

// =============================================================================
// HTML 转换辅助函数（轻量级实现，不引入额外依赖）
// =============================================================================

/// 将 HTML 转为纯文本：去标签、解码实体、压缩空白
fn html_to_text(html: &str) -> String {
    // 1. 去除 script/style/noscript 块
    let without_scripts = strip_html_blocks(html, &["script", "style", "noscript", "head"]);

    // 2. 去除所有 HTML 标签
    let tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let no_tags = tag_re.replace_all(&without_scripts, "");

    // 3. 解码 HTML 实体
    let decoded = decode_html_entities(&no_tags);

    // 4. 压缩连续空白为单个空格，保留换行
    let mut out = String::with_capacity(decoded.len());
    let mut prev_ws = false;
    for ch in decoded.chars() {
        if ch == '\n' || ch == '\r' {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            prev_ws = false;
        } else if ch.is_whitespace() {
            prev_ws = true;
        } else {
            if prev_ws && !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

/// 将 HTML 转为简易 Markdown：保留标题、列表、链接、代码块、段落结构
fn html_to_markdown(html: &str) -> String {
    // 1. 去除 script/style/head
    let without_scripts = strip_html_blocks(html, &["script", "style", "noscript", "head"]);

    // 2. 提取 <title> 用于首行（若有）
    let title = extract_first_match(html, &["title"])
        .map(|t| format!("# {}\n\n", t.trim()));

    // 3. 逐标签替换为 Markdown 等价物
    //    注意：顺序很重要，先处理块级元素
    let mut s = without_scripts;

    // 代码块 <pre><code>...</code></pre>
    let pre_code_re = regex::Regex::new(r"(?is)<pre[^>]*>[\s\S]*?<code[^>]*>([\s\S]*?)</code>[\s\S]*?</pre>").unwrap();
    s = pre_code_re.replace_all(&s, |c: &regex::Captures| {
        format!("\n```\n{}\n```\n", decode_html_entities(&c[1]))
    }).to_string();
    // 独立 <pre>
    let pre_re = regex::Regex::new(r"(?is)<pre[^>]*>([\s\S]*?)</pre>").unwrap();
    s = pre_re.replace_all(&s, |c: &regex::Captures| {
        format!("\n```\n{}\n```\n", decode_html_entities(&c[1]))
    }).to_string();
    // 行内 <code>
    let code_re = regex::Regex::new(r"(?is)<code[^>]*>([\s\S]*?)</code>").unwrap();
    s = code_re.replace_all(&s, |c: &regex::Captures| {
        format!("`{}`", decode_html_entities(&c[1]))
    }).to_string();

    // 标题 h1-h6
    for (tag, prefix) in [
        ("h1", "# "), ("h2", "## "), ("h3", "### "),
        ("h4", "#### "), ("h5", "##### "), ("h6", "###### "),
    ] {
        let re = regex::Regex::new(&format!(r"(?is)<{}[^>]*>([\s\S]*?)</{}>", tag, tag)).unwrap();
        s = re.replace_all(&s, |c: &regex::Captures| {
            format!("\n{}{}\n", prefix, html_to_text(&c[1]))
        }).to_string();
    }

    // 链接 <a href="...">text</a>
    let a_re = regex::Regex::new(r#"(?is)<a\s+[^>]*href=["']([^"']+)["'][^>]*>([\s\S]*?)</a>"#).unwrap();
    s = a_re.replace_all(&s, |c: &regex::Captures| {
        let href = &c[1];
        let text = html_to_text(&c[2]);
        if text.is_empty() {
            format!("[{}]({})", href, href)
        } else {
            format!("[{}]({})", text, href)
        }
    }).to_string();

    // 图片 <img src="..." alt="...">
    let img_re = regex::Regex::new(r#"(?is)<img\s+[^>]*src=["']([^"']+)["'][^>]*alt=["']([^"']*)["'][^>]*/??>"#).unwrap();
    s = img_re.replace_all(&s, |c: &regex::Captures| {
        format!("![{}]({})", &c[2], &c[1])
    }).to_string();
    let img_re2 = regex::Regex::new(r#"(?is)<img\s+[^>]*src=["']([^"']+)["'][^>]*/??>"#).unwrap();
    s = img_re2.replace_all(&s, |c: &regex::Captures| {
        format!("![]({})", &c[1])
    }).to_string();

    // 列表 <ul>/<ol> + <li>
    let li_re = regex::Regex::new(r"(?is)<li[^>]*>([\s\S]*?)</li>").unwrap();
    s = li_re.replace_all(&s, |c: &regex::Captures| {
        format!("\n- {}", html_to_text(&c[1]).replace('\n', " "))
    }).to_string();
    let ul_re = regex::Regex::new(r"(?is)</?[uo]l[^>]*>").unwrap();
    s = ul_re.replace_all(&s, "\n").to_string();

    // 引用 <blockquote>
    let bq_re = regex::Regex::new(r"(?is)<blockquote[^>]*>([\s\S]*?)</blockquote>").unwrap();
    s = bq_re.replace_all(&s, |c: &regex::Captures| {
        let inner = html_to_text(&c[1]);
        let quoted: Vec<String> = inner.lines().map(|l| format!("> {}", l)).collect();
        format!("\n{}\n", quoted.join("\n"))
    }).to_string();

    // 段落 <p> 和 <br>
    let p_re = regex::Regex::new(r"(?is)</p>").unwrap();
    s = p_re.replace_all(&s, "\n\n").to_string();
    let p_open_re = regex::Regex::new(r"(?is)<p[^>]*>").unwrap();
    s = p_open_re.replace_all(&s, "").to_string();
    let br_re = regex::Regex::new(r"(?is)<br\s*/?>").unwrap();
    s = br_re.replace_all(&s, "\n").to_string();

    // 强调 <strong>/<b> → **, <em>/<i> → *
    let strong_re = regex::Regex::new(r"(?is)</?(?:strong|b)[^>]*>").unwrap();
    s = strong_re.replace_all(&s, "**").to_string();
    let em_re = regex::Regex::new(r"(?is)</?(?:em|i)[^>]*>").unwrap();
    s = em_re.replace_all(&s, "*").to_string();

    // 去除剩余所有 HTML 标签
    let tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    s = tag_re.replace_all(&s, "").to_string();

    // 解码 HTML 实体
    s = decode_html_entities(&s);

    // 压缩 3+ 连续换行为 2 个
    let blank_re = regex::Regex::new(r"\n{3,}").unwrap();
    s = blank_re.replace_all(&s, "\n\n").to_string();

    let body = s.trim().to_string();
    if let Some(t) = title {
        format!("{}\n{}", t, body)
    } else {
        body
    }
}

/// 移除指定的 HTML 块标签（含内容）
fn strip_html_blocks(html: &str, tags: &[&str]) -> String {
    let mut result = html.to_string();
    for tag in tags {
        let pattern = format!(r"(?is)<{}[^>]*>[\s\S]*?</{}>", tag, tag);
        if let Ok(re) = regex::Regex::new(&pattern) {
            result = re.replace_all(&result, "").to_string();
        }
        // 处理自闭合或未闭合的 script/style
        let pattern_self = format!(r"(?is)<{}[^>]*/?>", tag);
        if let Ok(re) = regex::Regex::new(&pattern_self) {
            result = re.replace_all(&result, "").to_string();
        }
    }
    result
}

/// 提取指定标签的首次匹配内容（去标签）
fn extract_first_match(html: &str, tags: &[&str]) -> Option<String> {
    for tag in tags {
        let pattern = format!(r"(?is)<{}[^>]*>([\s\S]*?)</{}>", tag, tag);
        if let Ok(re) = regex::Regex::new(&pattern) {
            if let Some(caps) = re.captures(html) {
                return Some(html_to_text(&caps[1]));
            }
        }
    }
    None
}

/// 解码常见 HTML 实体
fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&copy;", "©")
        .replace("&reg;", "®")
        .replace("&trade;", "™")
        .replace("&hellip;", "…")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
}

/// 判断主机地址是否为内网/保留地址
///
/// 阻止 SSRF 攻击访问内部服务。
fn is_internal_address(host: &str) -> bool {
    let host = host.trim_end_matches('.');

    // 云元数据端点
    if host == "169.254.169.254" || host == "metadata.google.internal" {
        return true;
    }

    // localhost
    if host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "0.0.0.0" {
        return true;
    }

    // 尝试解析为 IP 地址
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) => {
                // 私有地址段
                if v4.is_private() || v4.is_loopback() || v4.is_link_local()
                    || v4.is_unspecified() || v4.is_broadcast()
                {
                    return true;
                }
                // 100.64.0.0/10 运营商级 NAT
                if v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64 {
                    return true;
                }
            }
            std::net::IpAddr::V6(v6) => {
                // 检测 IPv4-mapped IPv6 地址（如 ::ffff:127.0.0.1），递归检查其 IPv4 部分，
                // 防止通过 IPv4-mapped 形式绕过 SSRF 防护访问内网/元数据端点
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return is_internal_address(&v4.to_string());
                }
                if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                    return true;
                }
                // IPv6 私有地址 fc00::/7
                if (v6.segments()[0] & 0xfe00) == 0xfc00 {
                    return true;
                }
                // IPv6 链路本地 fe80::/10
                if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                    return true;
                }
            }
        }
    }

    false
}

/// 执行 ask_user：返回需要用户输入的提示
///
/// 参数: question (必须)
async fn execute_ask_user(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let question = get_string_arg(args, "question").map_err(|_| ToolError::InvalidArguments {
        tool: "ask_user".to_string(),
        message: "缺少必需参数 question".to_string(),
    })?;
    Ok(ToolExecutionResult::success(
        "ask_user",
        format!("[需要用户输入] {}", question),
    ))
}

// =============================================================================
// 新增工具执行函数
// =============================================================================

/// 执行 list_directory：列出目录内容
///
/// 参数: path (必须), recursive (可选，默认 false)
async fn execute_list_directory(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let dir_path = get_string_arg(args, "path").map_err(|_| ToolError::InvalidArguments {
        tool: "list_directory".to_string(),
        message: "缺少必需参数 path".to_string(),
    })?;

    let full_path = resolve_path(dir_path, context)?;

    let recursive = args
        .get("recursive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 检查路径是否为目录
    let metadata = tokio::fs::metadata(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "list_directory".to_string(),
            message: format!("无法访问路径 '{}': {}", full_path.display(), e),
        }
    })?;

    if !metadata.is_dir() {
        return Err(ToolError::ExecutionFailed {
            tool: "list_directory".to_string(),
            message: format!("'{}' 不是目录", full_path.display()),
        });
    }

    let mut entries = Vec::new();
    list_directory_recursive(&full_path, recursive, &mut entries).await?;

    let result = if entries.is_empty() {
        format!("目录 '{}' 为空", full_path.display())
    } else {
        format!(
            "目录 '{}' 内容 ({} 项):\n{}",
            full_path.display(),
            entries.len(),
            entries.join("\n")
        )
    };

    Ok(ToolExecutionResult::success(
        "list_directory",
        truncate_output_smart(&result, 50000),
    ))
}

/// 递归列出目录内容的辅助函数
///
/// 使用 Box::pin 处理递归 async fn，需要 Send 以支持 tokio::spawn
fn list_directory_recursive<'a>(
    dir: &'a Path,
    recursive: bool,
    entries: &'a mut Vec<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut read_dir = tokio::fs::read_dir(dir).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "list_directory".to_string(),
                message: format!("读取目录 '{}' 失败: {}", dir.display(), e),
            }
        })?;

        while let Some(entry) = read_dir.next_entry().await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "list_directory".to_string(),
                message: format!("读取目录条目失败: {}", e),
            }
        })? {
            let file_name = entry.file_name().to_string_lossy().to_string();
            let file_type = entry.file_type().await.map_err(|e| {
                ToolError::ExecutionFailed {
                    tool: "list_directory".to_string(),
                    message: format!("获取文件类型失败: {}", e),
                }
            })?;

            if file_type.is_dir() {
                entries.push(format!("[DIR]  {}", file_name));
                if recursive {
                    list_directory_recursive(&entry.path(), true, entries).await?;
                }
            } else {
                entries.push(format!("[FILE] {}", file_name));
            }
        }

        // 排序：目录在前，文件在后
        entries.sort_by(|a, b| {
            let a_is_dir = a.starts_with("[DIR]");
            let b_is_dir = b.starts_with("[DIR]");
            match (a_is_dir, b_is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.cmp(b),
            }
        });

        Ok(())
    })
}

/// 执行 create_directory：创建目录
///
/// 参数: path (必须)
async fn execute_create_directory(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let dir_path = get_string_arg(args, "path").map_err(|_| ToolError::InvalidArguments {
        tool: "create_directory".to_string(),
        message: "缺少必需参数 path".to_string(),
    })?;

    let full_path = resolve_path(dir_path, context)?;

    tokio::fs::create_dir_all(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "create_directory".to_string(),
            message: format!("创建目录 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "create_directory",
        format!("成功创建目录: {}", full_path.display()),
    ))
}

/// 执行 move_file：移动/重命名文件
///
/// 参数: source (必须), destination (必须)
async fn execute_move_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let source = get_string_arg(args, "source").map_err(|_| ToolError::InvalidArguments {
        tool: "move_file".to_string(),
        message: "缺少必需参数 source".to_string(),
    })?;
    let destination = get_string_arg(args, "destination").map_err(|_| ToolError::InvalidArguments {
        tool: "move_file".to_string(),
        message: "缺少必需参数 destination".to_string(),
    })?;

    let src_path = resolve_path(source, context)?;
    let dst_path = resolve_path(destination, context)?;

    // 确保目标父目录存在
    if let Some(parent) = dst_path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "move_file".to_string(),
                message: format!("创建目标目录 '{}' 失败: {}", parent.display(), e),
            }
        })?;
    }

    tokio::fs::rename(&src_path, &dst_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "move_file".to_string(),
            message: format!(
                "移动文件 '{}' -> '{}' 失败: {}",
                src_path.display(),
                dst_path.display(),
                e
            ),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "move_file",
        format!(
            "成功移动文件: {} -> {}",
            src_path.display(),
            dst_path.display()
        ),
    ))
}

/// 执行 copy_file：复制文件
///
/// 参数: source (必须), destination (必须)
async fn execute_copy_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let source = get_string_arg(args, "source").map_err(|_| ToolError::InvalidArguments {
        tool: "copy_file".to_string(),
        message: "缺少必需参数 source".to_string(),
    })?;
    let destination = get_string_arg(args, "destination").map_err(|_| ToolError::InvalidArguments {
        tool: "copy_file".to_string(),
        message: "缺少必需参数 destination".to_string(),
    })?;

    let src_path = resolve_path(source, context)?;
    let dst_path = resolve_path(destination, context)?;

    // 确保目标父目录存在
    if let Some(parent) = dst_path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "copy_file".to_string(),
                message: format!("创建目标目录 '{}' 失败: {}", parent.display(), e),
            }
        })?;
    }

    tokio::fs::copy(&src_path, &dst_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "copy_file".to_string(),
            message: format!(
                "复制文件 '{}' -> '{}' 失败: {}",
                src_path.display(),
                dst_path.display(),
                e
            ),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "copy_file",
        format!(
            "成功复制文件: {} -> {}",
            src_path.display(),
            dst_path.display()
        ),
    ))
}

/// 执行 get_file_info：获取文件元信息
///
/// 参数: path (必须)
async fn execute_get_file_info(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "path").map_err(|_| ToolError::InvalidArguments {
        tool: "get_file_info".to_string(),
        message: "缺少必需参数 path".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    let metadata = tokio::fs::metadata(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "get_file_info".to_string(),
            message: format!("无法获取文件信息 '{}': {}", full_path.display(), e),
        }
    })?;

    let file_type = if metadata.is_dir() {
        "目录"
    } else if metadata.is_symlink() {
        "符号链接"
    } else {
        "文件"
    };

    let size = metadata.len();
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let readonly = metadata.permissions().readonly();

    let result = format!(
        "路径: {}\n类型: {}\n大小: {} 字节\n修改时间 (Unix): {}\n只读: {}",
        full_path.display(),
        file_type,
        size,
        modified,
        readonly
    );

    Ok(ToolExecutionResult::success("get_file_info", result))
}

/// 执行 read_file_lines：读取文件指定行范围
///
/// 参数: path (必须), start_line (必须), end_line (必须)
/// 行号从 1 开始
async fn execute_read_file_lines(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "path").map_err(|_| ToolError::InvalidArguments {
        tool: "read_file_lines".to_string(),
        message: "缺少必需参数 path".to_string(),
    })?;

    let start_line = args
        .get("start_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "read_file_lines".to_string(),
            message: "缺少必需参数 start_line".to_string(),
        })? as usize;

    let end_line = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "read_file_lines".to_string(),
            message: "缺少必需参数 end_line".to_string(),
        })? as usize;

    if start_line == 0 || end_line == 0 {
        return Err(ToolError::InvalidArguments {
            tool: "read_file_lines".to_string(),
            message: "行号必须从 1 开始".to_string(),
        });
    }

    if start_line > end_line {
        return Err(ToolError::InvalidArguments {
            tool: "read_file_lines".to_string(),
            message: "start_line 不能大于 end_line".to_string(),
        });
    }

    let full_path = resolve_path(file_path, context)?;

    let content = tokio::fs::read_to_string(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "read_file_lines".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    // 行号从 1 开始，转为 0 索引
    let start_idx = (start_line - 1).min(total_lines);
    let end_idx = end_line.min(total_lines);

    if start_idx >= total_lines {
        return Ok(ToolExecutionResult::success(
            "read_file_lines",
            format!("文件共 {} 行，起始行 {} 超出范围", total_lines, start_line),
        ));
    }

    // 带行号输出
    let result_lines: Vec<String> = lines[start_idx..end_idx]
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}→{}", start_idx + i + 1, line))
        .collect();

    let result = format!(
        "文件: {} (共 {} 行，显示第 {}-{} 行)\n{}",
        full_path.display(),
        total_lines,
        start_idx + 1,
        end_idx,
        result_lines.join("\n")
    );

    Ok(ToolExecutionResult::success(
        "read_file_lines",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 file_index：获取文件索引概览
///
/// 参数: file_path (必须)
/// 返回文件大小、行数、函数/类型定义列表，适合在读取大文件前先查看结构。
async fn execute_file_index(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "file_index".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    // 检查路径安全
    if !full_path.exists() {
        return Ok(ToolExecutionResult::failure(
            "file_index",
            format!("文件不存在: {}", file_path),
        ));
    }

    let metadata = tokio::fs::metadata(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "file_index".to_string(),
            message: format!("无法获取文件信息 '{}': {}", full_path.display(), e),
        }
    })?;

    let content = tokio::fs::read_to_string(&full_path).await.unwrap_or_default();
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    // 提取函数/结构定义（正则预编译缓存，避免每次调用重复编译）
    use std::sync::OnceLock;
    static RUST_RE: OnceLock<regex::Regex> = OnceLock::new();
    static PYTHON_RE: OnceLock<regex::Regex> = OnceLock::new();
    static JS_RE: OnceLock<regex::Regex> = OnceLock::new();
    static CONST_RE: OnceLock<regex::Regex> = OnceLock::new();
    let rust_re = RUST_RE.get_or_init(|| regex::Regex::new(r"^(?:pub\s+)?(?:fn|struct|enum|trait|impl|type)\s+(\w+)").unwrap());
    let python_re = PYTHON_RE.get_or_init(|| regex::Regex::new(r"^def\s+(\w+)").unwrap());
    let js_re = JS_RE.get_or_init(|| regex::Regex::new(r"^(?:export\s+)?(?:function|class)\s+(\w+)").unwrap());
    let const_re = CONST_RE.get_or_init(|| regex::Regex::new(r"^const\s+(\w+)\s*=").unwrap());

    let mut symbols = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(caps) = rust_re.captures(trimmed) {
            symbols.push(format!("{} (line {})", &caps[1], i + 1));
        } else if let Some(caps) = python_re.captures(trimmed) {
            symbols.push(format!("{} (line {})", &caps[1], i + 1));
        } else if let Some(caps) = js_re.captures(trimmed) {
            symbols.push(format!("{} (line {})", &caps[1], i + 1));
        } else if let Some(caps) = const_re.captures(trimmed) {
            symbols.push(format!("{} (line {})", &caps[1], i + 1));
        }
    }

    let symbols_text = if symbols.is_empty() {
        "  (未检测到函数/类型定义)".to_string()
    } else {
        let mut s = symbols
            .iter()
            .take(50)
            .map(|sym| format!("  - {}", sym))
            .collect::<Vec<_>>()
            .join("\n");
        if symbols.len() > 50 {
            s.push_str(&format!("\n  ... 还有 {} 个", symbols.len() - 50));
        }
        s
    };

    let result = format!(
        "文件索引: {}\n大小: {} bytes\n总行数: {}\n\n主要符号:\n{}",
        file_path,
        metadata.len(),
        total_lines,
        symbols_text
    );

    Ok(ToolExecutionResult::success("file_index", result))
}

/// 执行 git_log：查看 Git 提交日志
///
/// 参数: count (可选，默认 10), path (可选)
async fn execute_git_log(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let count = args
        .get("count")
        .and_then(|v| v.as_u64())
        .unwrap_or(10);

    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["log", "--oneline"])
        .arg(format!("-{}", count))
        .current_dir(&context.working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    // 如果指定了路径，添加路径过滤
    if let Some(path) = get_optional_string_arg(args, "path") {
        cmd.arg("--").arg(path);
    }

    let output = cmd.output().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "git_log".to_string(),
        message: format!("执行 git log 失败: {}", e),
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() && !stderr.is_empty() {
        return Ok(ToolExecutionResult::failure(
            "git_log",
            format!("git log 错误: {}", stderr.trim()),
        ));
    }

    let result = if stdout.is_empty() {
        "没有提交记录".to_string()
    } else {
        truncate_output_smart(&stdout, 50000)
    };

    Ok(ToolExecutionResult::success("git_log", result))
}

/// 执行 git_show：查看 Git 提交内容
///
/// 参数: revision (必须)
async fn execute_git_show(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let revision = get_string_arg(args, "revision").map_err(|_| ToolError::InvalidArguments {
        tool: "git_show".to_string(),
        message: "缺少必需参数 revision".to_string(),
    })?;

    let output = tokio::process::Command::new("git")
        .args(["show", revision])
        .current_dir(&context.working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "git_show".to_string(),
            message: format!("执行 git show 失败: {}", e),
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        return Ok(ToolExecutionResult::failure(
            "git_show",
            format!("git show 错误: {}", stderr.trim()),
        ));
    }

    Ok(ToolExecutionResult::success(
        "git_show",
        truncate_output_smart(&stdout, 50000),
    ))
}

/// 执行 git_branch：列出/创建/删除分支
///
/// 参数: action (必须: "list"|"create"|"delete"), name (可选)
async fn execute_git_branch(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let action = get_string_arg(args, "action").map_err(|_| ToolError::InvalidArguments {
        tool: "git_branch".to_string(),
        message: "缺少必需参数 action".to_string(),
    })?;

    let (cmd_args, action_desc) = match action {
        "list" => (vec!["branch".to_string()], "列出分支"),
        "create" => {
            let name = get_string_arg(args, "name").map_err(|_| ToolError::InvalidArguments {
                tool: "git_branch".to_string(),
                message: "create 操作需要参数 name".to_string(),
            })?;
            (vec!["branch".to_string(), name.to_string()], "创建分支")
        }
        "delete" => {
            let name = get_string_arg(args, "name").map_err(|_| ToolError::InvalidArguments {
                tool: "git_branch".to_string(),
                message: "delete 操作需要参数 name".to_string(),
            })?;
            (vec!["branch".to_string(), "-d".to_string(), name.to_string()], "删除分支")
        }
        _ => {
            return Err(ToolError::InvalidArguments {
                tool: "git_branch".to_string(),
                message: format!("无效的 action: '{}'，支持: list/create/delete", action),
            });
        }
    };

    let output = tokio::process::Command::new("git")
        .args(&cmd_args)
        .current_dir(&context.working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "git_branch".to_string(),
            message: format!("执行 git branch 失败: {}", e),
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        return Ok(ToolExecutionResult::failure(
            "git_branch",
            format!("git branch {} 错误: {}", action_desc, stderr.trim()),
        ));
    }

    let result = if stdout.is_empty() && stderr.is_empty() {
        format!("{}成功", action_desc)
    } else if stdout.is_empty() {
        truncate_output_smart(&stderr, 50000)
    } else {
        truncate_output_smart(&stdout, 50000)
    };

    Ok(ToolExecutionResult::success("git_branch", result))
}

/// 执行 grep_search：正则搜索文件内容
///
/// 参数: pattern (必须), path (可选), file_pattern (可选), case_insensitive (可选)
/// 优先使用系统安装的 ripgrep (rg)，不可用时降级为逐文件正则匹配。
async fn execute_grep_search(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let pattern = get_string_arg(args, "pattern").map_err(|_| ToolError::InvalidArguments {
        tool: "grep_search".to_string(),
        message: "缺少必需参数 pattern".to_string(),
    })?;

    let case_insensitive = args
        .get("case_insensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let search_dir = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    // 优先使用 ripgrep
    if has_ripgrep() {
        return execute_grep_with_ripgrep(pattern, &search_dir, args, case_insensitive).await;
    }

    // 降级为逐文件正则匹配
    execute_grep_fallback(pattern, &search_dir, args, case_insensitive).await
}

/// 使用 ripgrep 执行正则搜索
async fn execute_grep_with_ripgrep(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
    case_insensitive: bool,
) -> ToolResult<ToolExecutionResult> {
    let file_pattern = get_optional_string_arg(args, "file_pattern");

    let mut cmd = tokio::process::Command::new("rg");
    cmd.arg("--line-number")
       .arg("--color=never")
       .arg("--max-count=50")      // 每个文件最多 50 条匹配
       .arg("--max-filesize=10M")   // 跳过大文件
       .arg("-e")
       .arg(pattern);

    if case_insensitive {
        cmd.arg("-i");
    }

    // 如果指定了文件模式过滤
    if let Some(glob_pattern) = file_pattern {
        if glob_pattern != "**/*" && !glob_pattern.is_empty() {
            cmd.arg("--glob").arg(glob_pattern);
        }
    }

    cmd.arg(search_dir);

    let output = cmd.output().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "grep_search".to_string(),
        message: format!("执行 ripgrep 失败: {}", e),
    })?;

    // rg 返回退出码 1 表示无匹配，2 表示错误
    let exit_code = output.status.code().unwrap_or(0);
    if exit_code == 2 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ToolError::ExecutionFailed {
            tool: "grep_search".to_string(),
            message: format!("ripgrep 执行错误: {}", stderr.trim()),
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    let result = if stdout.is_empty() {
        format!("未找到匹配正则 '{}' 的内容", pattern)
    } else {
        // 限制输出行数
        let lines: Vec<&str> = stdout.lines().take(100).collect();
        let count = lines.len();
        format!("找到匹配内容 (显示前 {} 行):\n{}", count, lines.join("\n"))
    };

    Ok(ToolExecutionResult::success("grep_search", truncate_output_smart(&result, 50000)))
}

/// 降级方案：逐文件正则匹配（无 ripgrep 时使用）
async fn execute_grep_fallback(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
    case_insensitive: bool,
) -> ToolResult<ToolExecutionResult> {
    // 编译正则表达式
    let re = regex::RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| ToolError::InvalidArguments {
            tool: "grep_search".to_string(),
            message: format!("无效的正则表达式 '{}': {}", pattern, e),
        })?;

    let file_glob = get_optional_string_arg(args, "file_pattern").unwrap_or("**/*");

    // 构建 glob 模式
    let full_glob = if Path::new(file_glob).is_absolute() {
        file_glob.replace('\\', "/")
    } else {
        let dir_str = search_dir.to_string_lossy().replace('\\', "/");
        format!("{}/{}", dir_str, file_glob)
    };

    let mut results = Vec::new();

    match glob::glob(&full_glob) {
        Ok(paths) => {
            for entry in paths {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                        continue;
                    }
                };

                // 只搜索文件
                if !entry.is_file() {
                    continue;
                }

                // 跳过忽略目录中的文件
                if should_skip_path(&entry) {
                    continue;
                }

                let file_content = match tokio::fs::read_to_string(&entry).await {
                    Ok(c) => c,
                    Err(_) => continue, // 跳过无法读取的文件
                };

                // 逐行正则匹配
                for (line_num, line) in file_content.lines().enumerate() {
                    if re.is_match(line) {
                        let file_path_str = entry.to_string_lossy().to_string();
                        results.push(format!("{}:{}: {}", file_path_str, line_num + 1, line));
                    }
                }
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "grep_search".to_string(),
                message: format!("无效的 glob 模式 '{}': {}", file_glob, e),
            });
        }
    }

    let count = results.len();
    let result = if results.is_empty() {
        format!("未找到匹配正则 '{}' 的内容", pattern)
    } else {
        format!(
            "找到 {} 处匹配:\n{}",
            count,
            results.join("\n")
        )
    };

    Ok(ToolExecutionResult::success(
        "grep_search",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 symbol_search：搜索代码符号定义
///
/// 参数: symbol (必须), path (可选)
/// 使用正则匹配 fn /struct /enum /impl /class /def /function 等定义模式
async fn execute_symbol_search(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let symbol = get_string_arg(args, "symbol").map_err(|_| ToolError::InvalidArguments {
        tool: "symbol_search".to_string(),
        message: "缺少必需参数 symbol".to_string(),
    })?;

    let search_dir = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    // 构建符号定义的正则模式
    // 匹配 Rust: fn/struct/enum/impl/trait, Python: def/class, JS/TS: function/class, Go: func/type
    let symbol_pattern = format!(
        r"(?:fn |struct |enum |impl |trait |class |def |function |func |type |interface )\s*{}",
        regex::escape(symbol)
    );

    let re = regex::Regex::new(&symbol_pattern).map_err(|e| ToolError::ExecutionFailed {
        tool: "symbol_search".to_string(),
        message: format!("编译符号正则失败: {}", e),
    })?;

    let full_glob = format!(
        "{}/**/*",
        search_dir.to_string_lossy().replace('\\', "/")
    );

    let mut results = Vec::new();

    match glob::glob(&full_glob) {
        Ok(paths) => {
            for entry in paths {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                        continue;
                    }
                };

                if !entry.is_file() {
                    continue;
                }

                // 跳过忽略目录中的文件
                if should_skip_path(&entry) {
                    continue;
                }

                let file_content = match tokio::fs::read_to_string(&entry).await {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                for (line_num, line) in file_content.lines().enumerate() {
                    if re.is_match(line) {
                        let file_path_str = entry.to_string_lossy().to_string();
                        results.push(format!("{}:{}: {}", file_path_str, line_num + 1, line.trim()));
                    }
                }
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "symbol_search".to_string(),
                message: format!("glob 搜索失败: {}", e),
            });
        }
    }

    let count = results.len();
    let result = if results.is_empty() {
        format!("未找到符号 '{}' 的定义", symbol)
    } else {
        format!(
            "找到 {} 个符号定义:\n{}",
            count,
            results.join("\n")
        )
    };

    Ok(ToolExecutionResult::success(
        "symbol_search",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 count_lines：统计代码行数
///
/// 参数: path (必须), file_pattern (可选)
async fn execute_count_lines(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let target_path = get_string_arg(args, "path").map_err(|_| ToolError::InvalidArguments {
        tool: "count_lines".to_string(),
        message: "缺少必需参数 path".to_string(),
    })?;

    let full_path = resolve_path(target_path, context)?;

    let file_glob = get_optional_string_arg(args, "file_pattern").unwrap_or("**/*");

    // 判断目标是文件还是目录
    let metadata = tokio::fs::metadata(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "count_lines".to_string(),
            message: format!("无法访问路径 '{}': {}", full_path.display(), e),
        }
    })?;

    if metadata.is_file() {
        // 单个文件：直接统计行数
        let content = tokio::fs::read_to_string(&full_path).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "count_lines".to_string(),
                message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
            }
        })?;
        let line_count = content.lines().count();
        return Ok(ToolExecutionResult::success(
            "count_lines",
            format!("{}: {} 行", full_path.display(), line_count),
        ));
    }

    // 目录：遍历匹配文件并统计
    let full_glob = if file_glob.starts_with('/') || file_glob.starts_with('\\') {
        file_glob.to_string()
    } else {
        let dir_str = full_path.to_string_lossy();
        format!("{}{}{}", dir_str, std::path::MAIN_SEPARATOR, file_glob)
    };

    let mut total_lines = 0usize;
    let mut file_count = 0usize;
    let mut file_details = Vec::new();

    match glob::glob(&full_glob) {
        Ok(paths) => {
            for entry in paths {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                        continue;
                    }
                };

                if !entry.is_file() {
                    continue;
                }

                // 跳过忽略目录中的文件
                if should_skip_path(&entry) {
                    continue;
                }

                let content = match tokio::fs::read_to_string(&entry).await {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                let line_count = content.lines().count();
                total_lines += line_count;
                file_count += 1;
                file_details.push(format!("{}: {} 行", entry.to_string_lossy(), line_count));
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "count_lines".to_string(),
                message: format!("无效的 glob 模式 '{}': {}", file_glob, e),
            });
        }
    }

    let result = if file_count == 0 {
        format!("在 '{}' 中未找到匹配 '{}' 的文件", full_path.display(), file_glob)
    } else {
        format!(
            "共 {} 个文件，{} 行:\n{}",
            file_count,
            total_lines,
            file_details.join("\n")
        )
    };

    Ok(ToolExecutionResult::success(
        "count_lines",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 repo_map：生成项目仓库符号地图
///
/// 参数: path (可选, 默认工作目录), max_tokens (可选, 默认 2000)
async fn execute_repo_map(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let target_path = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    let max_tokens = get_optional_string_arg(args, "max_tokens")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(2000);

    // 1 token ≈ 4 字符，限制在 [500, 8000] 区间
    let max_chars = (max_tokens.saturating_mul(4)).clamp(2000, 32000);

    let root = if target_path.is_dir() {
        target_path.clone()
    } else {
        return Err(ToolError::ExecutionFailed {
            tool: "repo_map".to_string(),
            message: format!("路径不是目录: {}", target_path.display()),
        });
    };

    // 在 spawn_blocking 中执行同步文件扫描，避免阻塞异步运行时
    let root_clone = root.clone();
    let (rendered, stats) = tokio::task::spawn_blocking(move || {
        let repo_map = crate::repo_map::RepoMap::build(&root_clone);
        let stats = repo_map.stats();
        let rendered = repo_map.render(max_chars);
        (rendered, stats)
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "repo_map".to_string(),
        message: format!("扫描任务失败: {}", e),
    })?;

    let header = format!(
        "# Repo Map: {} | {} files, {} symbols, {} refs, {} unique\n\n",
        target_path.display(),
        stats.file_count,
        stats.symbol_count,
        stats.reference_count,
        stats.unique_symbols
    );

    let full_output = format!("{}{}", header, rendered);

    Ok(ToolExecutionResult::success(
        "repo_map",
        truncate_output_smart(&full_output, 40000),
    ))
}

// =============================================================================
// 多文件原子编辑事务
// =============================================================================

/// 执行 begin_edit_transaction：开始一个多文件原子编辑事务
///
/// 参数: description (必需), affected_files (必需, 字符串数组)
async fn execute_begin_edit_transaction(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let callback = context
        .edit_transaction_callback
        .as_ref()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "begin_edit_transaction".to_string(),
            message: "编辑事务回调未配置（edit_transaction_callback 为 None）".to_string(),
        })?;

    let description = get_string_arg(args, "description")?;

    let affected_files: Vec<String> = args
        .get("affected_files")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "begin_edit_transaction".to_string(),
            message: "缺少必需的数组参数: affected_files".to_string(),
        })?
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();

    if affected_files.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "begin_edit_transaction".to_string(),
            message: "affected_files 不能为空".to_string(),
        });
    }

    let tx_id = callback
        .begin_transaction(description, affected_files.clone())
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "begin_edit_transaction".to_string(),
            message: format!("开始事务失败: {}", e),
        })?;

    let output = format!(
        "✓ 事务已开始\n  ID: {}\n  描述: {}\n  受影响文件 ({}):\n{}\n\n现在可以执行多个 edit_file/write_file 操作。全部成功后调用 commit_edit_transaction 提交；任一失败调用 rollback_edit_transaction 回滚。",
        tx_id,
        callback
            .get_transaction(&tx_id)
            .await
            .map(|t| t.description)
            .unwrap_or_default(),
        affected_files.len(),
        affected_files
            .iter()
            .map(|f| format!("    - {}", f))
            .collect::<Vec<_>>()
            .join("\n")
    );

    Ok(ToolExecutionResult::success(
        "begin_edit_transaction",
        output,
    ))
}

/// 执行 commit_edit_transaction：提交编辑事务
///
/// 参数: transaction_id (必需)
async fn execute_commit_edit_transaction(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let callback = context
        .edit_transaction_callback
        .as_ref()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "commit_edit_transaction".to_string(),
            message: "编辑事务回调未配置".to_string(),
        })?;

    let tx_id = get_string_arg(args, "transaction_id")?;

    let tx = callback
        .commit_transaction(tx_id)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "commit_edit_transaction".to_string(),
            message: format!("提交事务失败: {}", e),
        })?;

    let output = format_transaction_info("✓ 事务已提交", &tx);
    Ok(ToolExecutionResult::success(
        "commit_edit_transaction",
        output,
    ))
}

/// 执行 rollback_edit_transaction：回滚编辑事务
///
/// 参数: transaction_id (必需)
async fn execute_rollback_edit_transaction(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let callback = context
        .edit_transaction_callback
        .as_ref()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "rollback_edit_transaction".to_string(),
            message: "编辑事务回调未配置".to_string(),
        })?;

    let tx_id = get_string_arg(args, "transaction_id")?;

    let tx = callback
        .rollback_transaction(tx_id)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "rollback_edit_transaction".to_string(),
            message: format!("回滚事务失败: {}", e),
        })?;

    let output = format_transaction_info("✓ 事务已回滚（所有文件已恢复到事务开始前状态）", &tx);
    Ok(ToolExecutionResult::success(
        "rollback_edit_transaction",
        output,
    ))
}

/// 执行 list_edit_transactions：列出编辑事务
///
/// 参数: active_only (可选, 默认 false)
async fn execute_list_edit_transactions(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let callback = context
        .edit_transaction_callback
        .as_ref()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "list_edit_transactions".to_string(),
            message: "编辑事务回调未配置".to_string(),
        })?;

    let active_only = get_optional_bool_arg(args, "active_only").unwrap_or(false);

    let transactions = if active_only {
        callback.list_active_transactions().await
    } else {
        callback.list_all_transactions().await
    };

    if transactions.is_empty() {
        let label = if active_only { "活跃事务" } else { "事务" };
        return Ok(ToolExecutionResult::success(
            "list_edit_transactions",
            format!("（无{}）", label),
        ));
    }

    let mut output = if active_only {
        format!("活跃事务 ({}):\n", transactions.len())
    } else {
        format!("所有事务 ({}):\n", transactions.len())
    };

    for tx in &transactions {
        output.push_str(&format!(
            "\n  • [{}] {} ({})\n    文件: {}\n    操作数: {}\n",
            tx.id.chars().take(8).collect::<String>(),
            tx.description,
            tx.state,
            tx.affected_files.join(", "),
            tx.operations
        ));
        if let Some(reason) = &tx.failure_reason {
            output.push_str(&format!("    失败原因: {}\n", reason));
        }
    }

    Ok(ToolExecutionResult::success(
        "list_edit_transactions",
        output,
    ))
}

/// 格式化事务信息为可读文本
fn format_transaction_info(header: &str, tx: &crate::types::TransactionInfo) -> String {
    let mut output = format!("{}\n  ID: {}\n  描述: {}\n  状态: {}\n  操作数: {}\n",
        header, tx.id, tx.description, tx.state, tx.operations);
    output.push_str(&format!("  受影响文件 ({}):\n", tx.affected_files.len()));
    for f in &tx.affected_files {
        output.push_str(&format!("    - {}\n", f));
    }
    if let Some(cp) = &tx.checkpoint_id {
        output.push_str(&format!("  检查点: {}...\n", cp.chars().take(8).collect::<String>()));
    }
    if let Some(reason) = &tx.failure_reason {
        output.push_str(&format!("  失败原因: {}\n", reason));
    }
    output
}

/// 执行 env_info：获取环境信息
///
/// 无参数
async fn execute_env_info(
    _args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let family = std::env::consts::FAMILY;

    // 获取 PATH 环境变量
    let path_var = std::env::var("PATH").unwrap_or_else(|_| "<未设置>".to_string());
    // 获取 HOME/USERPROFILE（跨平台：Unix 用 HOME，Windows 用 USERPROFILE）
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| "<未设置>".to_string());
    // 获取 SHELL 或 COMSPEC
    let shell = std::env::var("SHELL")
        .or_else(|_| std::env::var("COMSPEC"))
        .unwrap_or_else(|_| "<未设置>".to_string());
    // 当前工作目录
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "<未知>".to_string());

    let result = format!(
        "操作系统: {}\n架构: {}\n系统族: {}\nShell: {}\n主目录: {}\n工作目录: {}\nPATH: {}",
        os, arch, family, shell, home, cwd, path_var
    );

    Ok(ToolExecutionResult::success(
        "env_info",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 list_processes：列出运行中的进程
///
/// 参数: filter (可选)
async fn execute_list_processes(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let filter = get_optional_string_arg(args, "filter");

    // 根据平台选择命令
    let (shell, shell_arg, command) = if cfg!(target_os = "windows") {
        ("cmd", "/C", "tasklist")
    } else {
        ("sh", "-c", "ps aux")
    };

    let output = tokio::process::Command::new(shell)
        .arg(shell_arg)
        .arg(command)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "list_processes".to_string(),
            message: format!("获取进程列表失败: {}", e),
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);

    // 如果有过滤条件，筛选匹配行
    let result = if let Some(filter) = filter {
        let filtered: Vec<&str> = stdout
            .lines()
            .filter(|line| line.to_lowercase().contains(&filter.to_lowercase()))
            .collect();
        if filtered.is_empty() {
            format!("未找到匹配 '{}' 的进程", filter)
        } else {
            filtered.join("\n")
        }
    } else {
        stdout.to_string()
    };

    Ok(ToolExecutionResult::success(
        "list_processes",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 disk_usage：查看磁盘使用情况
///
/// 参数: path (可选)
async fn execute_disk_usage(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let target_path = get_optional_string_arg(args, "path")
        .map(|p| resolve_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));

    // 计算目录大小
    let total_size = compute_dir_size(&target_path).await?;

    // 格式化大小
    let formatted_size = format_size(total_size);

    let result = format!(
        "路径: {}\n总大小: {} ({} 字节)",
        target_path.display(),
        formatted_size,
        total_size
    );

    Ok(ToolExecutionResult::success("disk_usage", result))
}

/// 递归计算目录大小
///
/// 使用 Box::pin 处理递归 async fn，需要 Send 以支持 tokio::spawn
fn compute_dir_size(path: &Path) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<u64>> + Send + '_>> {
    Box::pin(async move {
        let metadata = tokio::fs::metadata(path).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "disk_usage".to_string(),
                message: format!("无法访问路径 '{}': {}", path.display(), e),
            }
        })?;

        if metadata.is_file() {
            return Ok(metadata.len());
        }

        let mut total_size = 0u64;
        let mut entries = tokio::fs::read_dir(path).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "disk_usage".to_string(),
                message: format!("读取目录 '{}' 失败: {}", path.display(), e),
            }
        })?;

        while let Some(entry) = entries.next_entry().await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "disk_usage".to_string(),
                message: format!("读取目录条目失败: {}", e),
            }
        })? {
            let file_type = entry.file_type().await.map_err(|e| {
                ToolError::ExecutionFailed {
                    tool: "disk_usage".to_string(),
                    message: format!("获取文件类型失败: {}", e),
                }
            })?;

            if file_type.is_dir() {
                total_size += compute_dir_size(&entry.path()).await?;
            } else {
                total_size += entry.metadata().await.map(|m| m.len()).unwrap_or(0);
            }
        }

        Ok(total_size)
    })
}

/// 格式化文件大小为人类可读格式
fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

/// 执行 todo_write：管理任务列表
///
/// 参数: todos (必须，数组), merge (可选，布尔)
async fn execute_todo_write(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let todos = args.get("todos")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "todo_write".to_string(),
            message: "缺少必需参数 todos（数组）".to_string(),
        })?;

    // 格式化任务列表
    let mut output = String::from("任务列表已更新:\n");
    for todo in todos.iter() {
        let content = todo.get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("未命名任务");
        let status = todo.get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("pending");
        let priority = todo.get("priority")
            .and_then(|v| v.as_str())
            .unwrap_or("medium");

        let icon = match status {
            "completed" => "[x]",
            "in_progress" => "[~]",
            _ => "[ ]",
        };
        let prio = match priority {
            "high" => "!",
            "low" => "-",
            _ => " ",
        };
        output.push_str(&format!("{} {}{}. {}\n", icon, prio, priority.chars().next().unwrap_or(' '), content));
    }

    Ok(ToolExecutionResult::success("todo_write", output))
}

/// 执行 load_skill：按需加载 Skill 完整内容
///
/// 参数: skill_name (必须)
///
/// 通过 ToolContext 中的 `skill_loader` 回调加载指定 Skill 的完整内容。
/// 实现 Progressive Disclosure 模式：元数据常驻上下文，完整内容按需加载。
async fn execute_load_skill(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let skill_name = get_string_arg(args, "skill_name").map_err(|_| ToolError::InvalidArguments {
        tool: "load_skill".to_string(),
        message: "缺少必需参数 skill_name".to_string(),
    })?;

    // 检查 skill_loader 是否已注入
    let skill_loader = context.skill_loader.as_ref().ok_or_else(|| ToolError::ExecutionFailed {
        tool: "load_skill".to_string(),
        message: "Skill 加载器未初始化，load_skill 工具不可用。请在配置中启用插件系统。".to_string(),
    })?;

    // 调用 SkillLoader trait 加载 Skill 完整内容
    let loaded = skill_loader.load_skill_content(skill_name).map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "load_skill".to_string(),
            message: format!("加载 Skill '{}' 失败: {}", skill_name, e),
        }
    })?;

    // 构建输出内容
    let mut result = format!("# Skill: {}\n\n", loaded.name);
    result.push_str(&loaded.body);

    if !loaded.supporting_files.is_empty() {
        result.push_str("\n\n## 支持文件\n");
        for file in &loaded.supporting_files {
            result.push_str(&format!("- {}\n", file));
        }
    }

    if !loaded.scripts.is_empty() {
        result.push_str("\n## 脚本\n");
        for script in &loaded.scripts {
            result.push_str(&format!("- {}\n", script));
        }
    }

    Ok(ToolExecutionResult::success(
        "load_skill",
        truncate_output_smart(&result, 50000),
    ))
}

/// 执行 file_watch：检查文件状态（单次快照）
///
/// 参数: file_path (必须)
///
/// 返回文件大小、修改时间等信息。当前为单次检查，
/// 持续监听需要后续实现（避免引入 notify 依赖的复杂性，使用轮询方式）。
async fn execute_file_watch(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "file_watch".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    let metadata = tokio::fs::metadata(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "file_watch".to_string(),
            message: format!("无法获取文件信息 '{}': {}", full_path.display(), e),
        }
    })?;

    let size = metadata.len();
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let file_type = if metadata.is_dir() {
        "目录"
    } else if metadata.is_symlink() {
        "符号链接"
    } else {
        "文件"
    };

    let result = format!(
        "文件: {}\n类型: {}\n大小: {} bytes\n修改时间 (Unix): {}\n（当前为单次检查，持续监听需要后续实现）",
        file_path, file_type, size, modified
    );

    Ok(ToolExecutionResult::success("file_watch", result))
}

/// 执行 clipboard_read：读取系统剪贴板内容
///
/// 平台特定实现：
/// - Windows: 使用 PowerShell 的 Get-Clipboard
/// - 其他平台: 返回提示信息
async fn execute_clipboard_read(
    _args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    #[cfg(target_os = "windows")]
    {
        let output = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-command", "Get-Clipboard -Raw"])
            .output()
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "clipboard_read".to_string(),
                message: format!("调用 PowerShell 失败: {}", e),
            })?;

        if !output.status.success() {
            return Ok(ToolExecutionResult::failure(
                "clipboard_read",
                "读取剪贴板失败".to_string(),
            ));
        }

        let content = String::from_utf8_lossy(&output.stdout).to_string();
        Ok(ToolExecutionResult::success(
            "clipboard_read",
            truncate_output_smart(&content, 50000),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(ToolExecutionResult::success(
            "clipboard_read",
            "剪贴板读取功能需要平台特定实现（当前仅支持 Windows）".to_string(),
        ))
    }
}

/// 执行 clipboard_write：写入内容到系统剪贴板
///
/// 参数: text (必须)
///
/// 平台特定实现：
/// - Windows: 使用 PowerShell 的 Set-Clipboard
/// - 其他平台: 返回提示信息
async fn execute_clipboard_write(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let text = get_string_arg(args, "text").map_err(|_| ToolError::InvalidArguments {
        tool: "clipboard_write".to_string(),
        message: "缺少必需参数 text".to_string(),
    })?;

    #[cfg(target_os = "windows")]
    {
        // PowerShell 中单引号需要转义为两个单引号
        let escaped = text.replace('\'', "''");
        let ps_command = format!("Set-Clipboard -Value '{}'", escaped);

        let output = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-command", &ps_command])
            .output()
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "clipboard_write".to_string(),
                message: format!("调用 PowerShell 失败: {}", e),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Ok(ToolExecutionResult::failure(
                "clipboard_write",
                format!("写入剪贴板失败: {}", stderr.trim()),
            ));
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = &text; // 避免未使用变量警告
        return Ok(ToolExecutionResult::success(
            "clipboard_write",
            "剪贴板写入功能需要平台特定实现（当前仅支持 Windows）".to_string(),
        ));
    }

    Ok(ToolExecutionResult::success(
        "clipboard_write",
        format!("已写入剪贴板 ({} 字符)", text.len()),
    ))
}

/// 执行 read_image：读取图像文件并返回 Base64 编码数据
///
/// 参数: file_path (必须)
///
/// 读取图像文件，返回 Base64 编码数据和 MIME 类型，
/// 用于多模态分析（将图像发送给支持视觉的模型）。
async fn execute_read_image(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    use base64::Engine as _;

    let file_path = get_string_arg(args, "file_path").map_err(|_| ToolError::InvalidArguments {
        tool: "read_image".to_string(),
        message: "缺少必需参数 file_path".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    let data = tokio::fs::read(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "read_image".to_string(),
            message: format!("读取图像失败: {}", e),
        }
    })?;

    // 检测 MIME 类型
    let media_type = match full_path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "image/png",
    };

    let base64_data = base64::engine::general_purpose::STANDARD.encode(&data);

    Ok(ToolExecutionResult::success(
        "read_image",
        format!(
            "图像已读取: {} ({} bytes, {})\nmedia_type={}\nbase64={}",
            file_path,
            data.len(),
            media_type,
            media_type,
            base64_data
        ),
    ))
}

/// 执行 code_review：优先级代码审查
///
/// 参数: files (必须，数组) - 要审查的文件路径列表
///       focus (可选) - 审查重点（如 "security", "performance"）
async fn execute_code_review(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let files = args.get("files").and_then(|v| v.as_array()).ok_or_else(|| {
        ToolError::InvalidArguments {
            tool: "code_review".to_string(),
            message: "缺少必需参数 files（文件路径数组）".to_string(),
        }
    })?;

    if files.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "code_review".to_string(),
            message: "files 不能为空".to_string(),
        });
    }

    let focus = get_optional_string_arg(args, "focus").unwrap_or("all");

    let mut file_contents = Vec::new();
    let mut errors = Vec::new();

    for file_val in files {
        if let Some(path) = file_val.as_str() {
            let full_path = resolve_path(path, context)?;
            match tokio::fs::read_to_string(&full_path).await {
                Ok(content) => {
                    let truncated = if context.max_file_read_size > 0
                        && content.len() > context.max_file_read_size
                    {
                        let t = safe_truncate(&content, context.max_file_read_size);
                        format!("{}\n\n[文件过大，已截断到 {} 字节]", t, context.max_file_read_size)
                    } else {
                        content
                    };
                    file_contents.push((path.to_string(), truncated));
                }
                Err(e) => {
                    errors.push(format!("读取 '{}' 失败: {}", path, e));
                }
            }
        }
    }

    let mut output = String::new();
    output.push_str("═══════════════════════════════════════\n");
    output.push_str("          优先级代码审查\n");
    output.push_str("═══════════════════════════════════════\n\n");
    output.push_str(&format!("审查重点: {}\n", focus));
    output.push_str(&format!("审查文件: {} 个\n", file_contents.len()));
    if !errors.is_empty() {
        output.push_str(&format!("读取失败: {} 个\n", errors.len()));
        for e in &errors {
            output.push_str(&format!("  - {}\n", e));
        }
    }
    output.push('\n');

    output.push_str("───────────────────────────────\n");
    output.push_str("优先级定义:\n");
    output.push_str("  P0-严重: 安全漏洞、数据丢失、崩溃、硬编码密钥\n");
    output.push_str("  P1-高:   逻辑错误、缺失错误处理、资源泄漏\n");
    output.push_str("  P2-中:   代码质量、性能问题、可维护性\n");
    output.push_str("  P3-低:   命名、风格、微小改进\n");
    output.push('\n');

    output.push_str("───────────────────────────────\n");
    output.push_str("请审查以下文件内容，按 JSON 格式输出发现:\n");
    output.push_str(r#"{"findings": [{"priority": "P0", "file": "...", "line": 42, "category": "security", "message": "...", "suggestion": "..."}], "summary": "..."}"#);
    output.push_str("\n\n");

    for (path, content) in &file_contents {
        output.push_str(&format!("━━━ {} ━━━\n", path));
        output.push_str(content);
        if !content.ends_with('\n') {
            output.push('\n');
        }
        output.push('\n');
    }

    Ok(ToolExecutionResult::success("code_review", output))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;
    use tempfile::TempDir;

    /// 创建测试用的临时目录和上下文
    fn test_context(temp_dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: temp_dir.to_string_lossy().to_string(),
            plan_mode: false,
            skip_approval: true,
            timeout_ms: 5000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 0,
            os_sandbox_config: None,
            checkpoint_callback: None,
            edit_transaction_callback: None,
            skill_loader: None,
            output_callback: None,
            allowed_commands: None,
            tool_timeouts: Default::default(),
            permission_rules: Default::default(),            protected_files: Default::default(),        }
    }

    #[tokio::test]
    async fn test_execute_tool_not_found() {
        let registry = Arc::new(ToolRegistry::new());
        let executor = ToolExecutor::new(registry, ToolContext::default());

        let result = executor.execute("nonexistent", &serde_json::json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_plan_mode_blocks_write() {
        let registry = Arc::new(ToolRegistry::default());
        let context = ToolContext {
            plan_mode: true,
            ..Default::default()
        };
        let executor = ToolExecutor::new(registry, context);

        // 在 Plan Mode 下执行写操作应该被拒绝
        let result = executor
            .execute("write_file", &serde_json::json!({"file_path": "/test.txt", "content": "data"}))
            .await;

        assert!(result.is_err());
    }

    // ── read_file 测试 ──

    #[tokio::test]
    async fn test_read_file_basic() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello world\nline 2\nline 3").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("read_file", &serde_json::json!({"file_path": "test.txt"}))
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        // 带行号格式：行号\t内容
        assert!(content.contains("hello world"));
        assert!(content.contains("1"));
        assert!(content.contains("2"));
    }

    #[tokio::test]
    async fn test_read_file_with_offset_and_limit() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line 1\nline 2\nline 3\nline 4\nline 5").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("read_file", &serde_json::json!({"file_path": "test.txt", "offset": 1, "limit": 2}))
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        // 带行号格式，offset=1 表示从第 2 行开始，limit=2 取 2 行
        assert!(content.contains("line 2"));
        assert!(content.contains("line 3"));
        assert!(!content.contains("line 1"));
    }

    #[tokio::test]
    async fn test_read_file_not_found() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("read_file", &serde_json::json!({"file_path": "nonexistent.txt"}))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_read_file_missing_path_arg() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("read_file", &serde_json::json!({}))
            .await
            .unwrap();

        // JSON Schema 验证失败返回 Ok(failure) 而非 Err
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("参数验证失败"));
    }

    // ── JSON Schema 验证测试 ──

    #[tokio::test]
    async fn test_json_schema_validation() {
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, ToolContext::default());

        // read_file 需要 file_path 参数
        let args = serde_json::json!({}); // 缺少 file_path
        let result = executor.execute("read_file", &args).await.unwrap();

        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("参数验证失败"));
    }

    // ── 工具超时配置测试 ──

    #[tokio::test]
    async fn test_tool_timeout_configurable() {
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, ToolContext::default());

        // 验证工具超时配置
        let reg = executor.registry();
        let read_file = reg.get("read_file").unwrap();
        assert_eq!(read_file.default_timeout_secs, 30);

        let run_command = reg.get("run_command").unwrap();
        assert_eq!(run_command.default_timeout_secs, 300);

        let web_fetch = reg.get("web_fetch").unwrap();
        assert_eq!(web_fetch.default_timeout_secs, 60);

        let web_search = reg.get("web_search").unwrap();
        assert_eq!(web_search.default_timeout_secs, 30);

        let git_log = reg.get("git_log").unwrap();
        assert_eq!(git_log.default_timeout_secs, 60);
    }

    #[tokio::test]
    async fn test_tool_timeout_context_override() {
        let registry = Arc::new(ToolRegistry::default());
        let mut context = ToolContext::default();
        // 通过 ToolContext 覆盖 read_file 的超时
        context.tool_timeouts.insert("read_file".to_string(), 10);
        let executor = ToolExecutor::new(registry, context);

        // 验证 ToolContext 的覆盖优先于工具默认超时
        let reg = executor.registry();
        let read_file = reg.get("read_file").unwrap();
        assert_eq!(read_file.default_timeout_secs, 30); // 工具默认仍是 30
        assert_eq!(
            executor.context().tool_timeouts.get("read_file"),
            Some(&10)
        ); // 但 context 覆盖为 10
    }

    #[tokio::test]
    async fn test_file_index_basic() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.rs");
        tokio::fs::write(&file_path, "fn main() {}\nfn helper() {}\n")
            .await
            .unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
        let args = serde_json::json!({"file_path": "test.rs"});

        let result = executor.execute("file_index", &args).await.unwrap();
        assert!(result.success);
        let content = result.content.unwrap();
        assert!(content.contains("main"));
        assert!(content.contains("helper"));
    }

    // ── write_file 测试 ──

    #[tokio::test]
    async fn test_write_file_basic() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("write_file", &serde_json::json!({"file_path": "output.txt", "content": "hello"}))
            .await
            .unwrap();

        assert!(result.success);

        // 验证文件内容
        let content = tokio::fs::read_to_string(temp_dir.path().join("output.txt"))
            .await
            .unwrap();
        assert_eq!(content, "hello");
    }

    #[tokio::test]
    async fn test_write_file_creates_parent_dirs() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("write_file", &serde_json::json!({"file_path": "sub/dir/output.txt", "content": "nested"}))
            .await
            .unwrap();

        assert!(result.success);

        let content = tokio::fs::read_to_string(temp_dir.path().join("sub/dir/output.txt"))
            .await
            .unwrap();
        assert_eq!(content, "nested");
    }

    // ── edit_file 测试 ──

    #[tokio::test]
    async fn test_edit_file_basic() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("edit.txt");
        tokio::fs::write(&file_path, "hello world").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("edit_file", &serde_json::json!({"file_path": "edit.txt", "old_str": "world", "new_str": "rust"}))
            .await
            .unwrap();

        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "hello rust");
    }

    #[tokio::test]
    async fn test_edit_file_no_match() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("edit.txt");
        tokio::fs::write(&file_path, "hello world").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("edit_file", &serde_json::json!({"file_path": "edit.txt", "old_str": "not_found", "new_str": "rust"}))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_edit_file_multiple_matches() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("edit.txt");
        tokio::fs::write(&file_path, "aaa bbb aaa").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("edit_file", &serde_json::json!({"file_path": "edit.txt", "old_str": "aaa", "new_str": "ccc"}))
            .await;

        assert!(result.is_err());
    }

    // ── delete_file 测试 ──

    #[tokio::test]
    async fn test_delete_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("delete_me.txt");
        tokio::fs::write(&file_path, "to be deleted").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("delete_file", &serde_json::json!({"file_path": "delete_me.txt"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(!file_path.exists());
    }

    // ── search_files 测试 ──

    #[tokio::test]
    async fn test_search_files() {
        let temp_dir = tempfile::tempdir().unwrap();
        tokio::fs::write(temp_dir.path().join("a.rs"), "").await.unwrap();
        tokio::fs::write(temp_dir.path().join("b.txt"), "").await.unwrap();
        tokio::fs::write(temp_dir.path().join("c.rs"), "").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("search_files", &serde_json::json!({"pattern": "**/*.rs"}))
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        assert!(content.contains("a.rs"));
        assert!(content.contains("c.rs"));
        assert!(!content.contains("b.txt"));
    }

    // ── search_content 测试 ──

    #[tokio::test]
    async fn test_search_content() {
        let temp_dir = tempfile::tempdir().unwrap();
        tokio::fs::write(temp_dir.path().join("a.txt"), "hello world\nfoo bar").await.unwrap();
        tokio::fs::write(temp_dir.path().join("b.txt"), "no match here").await.unwrap();
        tokio::fs::write(temp_dir.path().join("c.txt"), "hello rust").await.unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("search_content", &serde_json::json!({"pattern": "hello"}))
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        assert!(content.contains("a.txt"));
        assert!(content.contains("c.txt"));
        assert!(!content.contains("b.txt"));
    }

    // ── run_command 测试 ──

    #[tokio::test]
    async fn test_run_command_basic() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 使用跨平台的 echo 命令
        let result = executor
            .execute("run_command", &serde_json::json!({"command": "echo hello"}))
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        assert!(content.contains("hello"));
    }

    #[tokio::test]
    async fn test_run_command_whitelist_blocks_unauthorized() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let mut context = test_context(temp_dir.path());
        context.allowed_commands = Some(vec!["echo".to_string()]);
        let executor = ToolExecutor::new(registry, context);

        let args = serde_json::json!({"command": "rm -rf /tmp/test", "timeout": 10});
        let result = executor.execute("run_command", &args).await.unwrap();

        assert!(!result.success);
        assert!(
            result.error.as_ref().unwrap().contains("不在白名单中"),
            "期望错误信息包含'不在白名单中'，实际: {:?}",
            result.error
        );
    }

    #[tokio::test]
    #[ignore] // 超时测试在 CI 环境下行为不稳定，手动测试时使用 --ignored 运行
    async fn test_run_command_timeout() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 使用 timeout 命令（Windows 自带），设置比 timeout 更短的超时来触发
        // timeout /t 10 = 等 10 秒，我们设置 200ms 超时
        let result = executor
            .execute(
                "run_command",
                &serde_json::json!({"command": "timeout /t 10 /nobreak", "timeout_ms": 200}),
            )
            .await;

        // 超时应该返回错误
        assert!(result.is_err(), "期望超时错误，但得到: {:?}", result);
    }

    #[tokio::test]
    async fn test_run_command_background() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 在后台执行一个快速命令
        let result = executor
            .execute(
                "run_command",
                &serde_json::json!({
                    "command": "echo hello_background",
                    "run_in_background": true
                }),
            )
            .await
            .unwrap();

        assert!(result.success);
        let content = result.content.unwrap();
        assert!(content.contains("后台命令已启动"), "期望包含'后台命令已启动'，实际: {}", content);

        // 提取进程 ID
        let id_str = content
            .split("ID: ")
            .nth(1)
            .and_then(|s| s.split(')').next())
            .unwrap_or("0");
        let id: u64 = id_str.trim().parse().unwrap_or(0);
        assert!(id > 0, "期望进程 ID > 0，实际: {} (content: {})", id, content);

        // 等待命令完成并让后台读取任务消费管道
        tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;

        // 检查进程状态
        let check_result = executor
            .execute("check_command", &serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert!(check_result.success);
        let check_content = check_result.content.unwrap();
        assert!(check_content.contains("已结束"), "期望'已结束'，实际: {}", check_content);
        // 验证 stdout 被捕获（关键：修复前这里永远为空）
        assert!(
            check_content.contains("hello_background"),
            "期望 stdout 包含 'hello_background'，实际: {}",
            check_content
        );

        // 列出后台进程
        let list_result = executor
            .execute("list_background_commands", &serde_json::json!({}))
            .await
            .unwrap();
        assert!(list_result.success);
        let list_content = list_result.content.unwrap();
        assert!(list_content.contains("后台进程列表"), "期望'后台进程列表'，实际: {}", list_content);
    }

    #[tokio::test]
    async fn test_list_background_commands_empty() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("list_background_commands", &serde_json::json!({}))
            .await
            .unwrap();

        assert!(result.success);
        assert_eq!(result.content.unwrap(), "没有后台进程");
    }

    #[tokio::test]
    async fn test_check_command_not_found() {
        let temp_dir = tempfile::tempdir().unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        let result = executor
            .execute("check_command", &serde_json::json!({"id": 99999}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap().contains("不存在"));
    }

    // ── 辅助函数测试 ──

    #[test]
    fn test_resolve_path_relative() {
        let context = ToolContext {
            working_dir: "/home/user/project".to_string(),
            ..Default::default()
        };
        let resolved = resolve_path("src/main.rs", &context).unwrap();
        assert_eq!(
            resolved,
            PathBuf::from("/home/user/project/src/main.rs")
        );
    }

    #[test]
    fn test_resolve_path_absolute_rejected() {
        let context = ToolContext {
            working_dir: "/home/user/project".to_string(),
            ..Default::default()
        };
        // 绝对路径应被拒绝
        assert!(resolve_path("/etc/config.toml", &context).is_err());
    }

    #[test]
    fn test_resolve_path_traversal_rejected() {
        let context = ToolContext {
            working_dir: "/home/user/project".to_string(),
            ..Default::default()
        };
        // 路径遍历应被拒绝
        assert!(resolve_path("../../etc/passwd", &context).is_err());
        assert!(resolve_path("../../../etc/shadow", &context).is_err());
    }

    #[test]
    fn test_resolve_path_normal_relative() {
        let context = ToolContext {
            working_dir: "/home/user/project".to_string(),
            ..Default::default()
        };
        // 正常相对路径应成功
        assert!(resolve_path("src/main.rs", &context).is_ok());
        assert!(resolve_path("a/b/c.txt", &context).is_ok());
    }

    // ── 智能截断测试 ──

    #[test]
    fn test_truncate_output_smart_head_tail() {
        let content = "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10";
        let result = truncate_output_smart(content, 30);
        assert!(result.contains("line1"));
        assert!(result.contains("line10"));
        assert!(result.contains("已截断"));
    }

    #[test]
    fn test_truncate_output_smart_no_truncation() {
        let content = "short content";
        let result = truncate_output_smart(content, 100);
        assert_eq!(result, content);
    }

    // ── 撤销功能测试 ──

    #[tokio::test]
    async fn test_undo_empty_stack() {
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, ToolContext::default());

        let result = executor.undo_last().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_undo_write_file_new() {
        let temp_dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 写入新文件
        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": "new.txt", "content": "new content"}),
            )
            .await
            .unwrap();

        let file_path = temp_dir.path().join("new.txt");
        assert!(file_path.exists());
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "new content");

        // 撤销
        let result = executor.undo_last().await;
        assert!(result.is_ok());

        // 文件应被删除（因为原本不存在）
        assert!(!file_path.exists());
    }

    #[tokio::test]
    async fn test_undo_write_file_overwrite() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("existing.txt");
        std::fs::write(&file_path, "original content").unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 覆盖写入
        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": "existing.txt", "content": "new content"}),
            )
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "new content");

        // 撤销
        let result = executor.undo_last().await;
        assert!(result.is_ok());

        // 文件内容应恢复为原始内容
        assert_eq!(
            std::fs::read_to_string(&file_path).unwrap(),
            "original content"
        );
    }

    #[tokio::test]
    async fn test_undo_edit_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("edit.txt");
        std::fs::write(&file_path, "hello world").unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 编辑文件
        executor
            .execute(
                "edit_file",
                &serde_json::json!({
                    "file_path": "edit.txt",
                    "old_str": "hello",
                    "new_str": "goodbye"
                }),
            )
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "goodbye world");

        // 撤销
        let result = executor.undo_last().await;
        assert!(result.is_ok());

        // 文件内容应恢复
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "hello world");
    }

    #[tokio::test]
    async fn test_undo_delete_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("delete_me.txt");
        std::fs::write(&file_path, "important content").unwrap();

        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 删除文件
        executor
            .execute(
                "delete_file",
                &serde_json::json!({"file_path": "delete_me.txt"}),
            )
            .await
            .unwrap();

        assert!(!file_path.exists());

        // 撤销
        let result = executor.undo_last().await;
        assert!(result.is_ok());

        // 文件应被重新创建，内容恢复
        assert!(file_path.exists());
        assert_eq!(
            std::fs::read_to_string(&file_path).unwrap(),
            "important content"
        );
    }

    #[tokio::test]
    async fn test_undo_stack_size() {
        let temp_dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        assert_eq!(executor.undo_stack_size().await, 0);

        // 执行两次写操作
        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": "a.txt", "content": "a"}),
            )
            .await
            .unwrap();
        assert_eq!(executor.undo_stack_size().await, 1);

        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": "b.txt", "content": "b"}),
            )
            .await
            .unwrap();
        assert_eq!(executor.undo_stack_size().await, 2);

        // 撤销一次
        executor.undo_last().await.unwrap();
        assert_eq!(executor.undo_stack_size().await, 1);

        // b.txt 应被删除，a.txt 应仍存在
        assert!(temp_dir.path().join("a.txt").exists());
        assert!(!temp_dir.path().join("b.txt").exists());
    }

    #[tokio::test]
    async fn test_undo_multiple_operations() {
        let temp_dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

        // 1. 写入文件
        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": "multi.txt", "content": "line1\nline2\nline3"}),
            )
            .await
            .unwrap();

        // 2. 编辑文件
        executor
            .execute(
                "edit_file",
                &serde_json::json!({
                    "file_path": "multi.txt",
                    "old_str": "line2",
                    "new_str": "LINE2"
                }),
            )
            .await
            .unwrap();

        let file_path = temp_dir.path().join("multi.txt");
        assert_eq!(
            std::fs::read_to_string(&file_path).unwrap(),
            "line1\nLINE2\nline3"
        );

        // 撤销编辑
        executor.undo_last().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file_path).unwrap(),
            "line1\nline2\nline3"
        );

        // 撤销写入
        executor.undo_last().await.unwrap();
        assert!(!file_path.exists());
    }

    // ── HTML 转换辅助函数测试 ──

    #[test]
    fn test_html_to_text_basic() {
        let html = r#"<html><head><title>Test</title></head><body><p>Hello <b>World</b></p><script>evil();</script></body></html>"#;
        let text = html_to_text(html);
        assert!(text.contains("Hello World"));
        assert!(!text.contains("evil"));
        assert!(!text.contains("<"));
    }

    #[test]
    fn test_html_to_text_decodes_entities() {
        let html = "<p>a &amp; b &lt; c &gt; d &quot;e&quot; &#39;f&#39;</p>";
        let text = html_to_text(html);
        assert_eq!(text, "a & b < c > d \"e\" 'f'");
    }

    #[test]
    fn test_html_to_text_compresses_whitespace() {
        let html = "<p>line1\n\n\n   line2   \n   line3</p>";
        let text = html_to_text(html);
        assert!(text.contains("line1"));
        assert!(text.contains("line2"));
        assert!(text.contains("line3"));
        // 不应有 3+ 连续空格
        assert!(!text.contains("   "));
    }

    #[test]
    fn test_html_to_markdown_headings() {
        let html = r#"<h1>Title</h1><h2>Section</h2><p>Body</p>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("# Title"));
        assert!(md.contains("## Section"));
        assert!(md.contains("Body"));
    }

    #[test]
    fn test_html_to_markdown_code_block() {
        let html = r#"<pre><code>fn main() {
    println!("hi");
}</code></pre>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("```"));
        assert!(md.contains("fn main()"));
        assert!(md.contains("println!"));
    }

    #[test]
    fn test_html_to_markdown_inline_code() {
        let html = "<p>Use <code>cargo build</code> to compile.</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("`cargo build`"));
    }

    #[test]
    fn test_html_to_markdown_links() {
        let html = r#"<p><a href="https://example.com">Example</a> site</p>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("[Example](https://example.com)"));
    }

    #[test]
    fn test_html_to_markdown_images() {
        let html = r#"<img src="/img/logo.png" alt="Logo">"#;
        let md = html_to_markdown(html);
        assert!(md.contains("![Logo](/img/logo.png)"));
    }

    #[test]
    fn test_html_to_markdown_lists() {
        let html = "<ul><li>Apple</li><li>Banana</li></ul>";
        let md = html_to_markdown(html);
        assert!(md.contains("- Apple"));
        assert!(md.contains("- Banana"));
    }

    #[test]
    fn test_html_to_markdown_blockquote() {
        let html = "<blockquote>To be or not to be</blockquote>";
        let md = html_to_markdown(html);
        assert!(md.contains("> To be or not to be"));
    }

    #[test]
    fn test_html_to_markdown_emphasis() {
        let html = "<p><strong>bold</strong> and <em>italic</em></p>";
        let md = html_to_markdown(html);
        assert!(md.contains("**bold**"));
        assert!(md.contains("*italic*"));
    }

    #[test]
    fn test_html_to_markdown_strips_scripts() {
        let html = r#"<script>alert("xss")</script><p>safe</p>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("safe"));
        assert!(!md.contains("alert"));
        assert!(!md.contains("xss"));
    }

    #[test]
    fn test_decode_html_entities_all() {
        assert_eq!(decode_html_entities("&amp;"), "&");
        assert_eq!(decode_html_entities("&lt;"), "<");
        assert_eq!(decode_html_entities("&gt;"), ">");
        assert_eq!(decode_html_entities("&quot;"), "\"");
        assert_eq!(decode_html_entities("&#39;&apos;"), "''");
        assert_eq!(decode_html_entities("&nbsp;"), " ");
        assert_eq!(decode_html_entities("&copy;&reg;&trade;"), "©®™");
        assert_eq!(decode_html_entities("&hellip;&mdash;&ndash;"), "…—–");
    }

    #[test]
    fn test_strip_html_blocks() {
        let html = "<div>before</div><script>evil()</script><style>.x{}</style>after";
        let result = strip_html_blocks(html, &["script", "style"]);
        assert!(result.contains("before"));
        assert!(result.contains("after"));
        assert!(!result.contains("evil"));
        assert!(!result.contains(".x{}"));
    }

    #[test]
    fn test_extract_first_match() {
        let html = "<head><title>My Page Title</title></head><body>x</body>";
        let title = extract_first_match(html, &["title"]);
        assert_eq!(title, Some("My Page Title".to_string()));
    }

    #[test]
    fn test_html_to_markdown_complex_doc() {
        let html = r#"<!DOCTYPE html>
<html><head><title>Test Page</title><style>body{color:red}</style></head>
<body>
<h1>Welcome</h1>
<p>This is a <a href="https://example.com">link</a> in a paragraph.</p>
<h2>Code Example</h2>
<pre><code>let x = 42;</code></pre>
<ul><li>First</li><li>Second</li></ul>
<script>console.log("hidden");</script>
</body></html>"#;
        let md = html_to_markdown(html);
        // title 作为首行 H1
        assert!(md.contains("# Test Page"));
        // body 中的 h1 仍转换为 # Welcome
        assert!(md.contains("# Welcome"));
        assert!(md.contains("## Code Example"));
        assert!(md.contains("[link](https://example.com)"));
        assert!(md.contains("let x = 42"));
        assert!(md.contains("- First"));
        assert!(md.contains("- Second"));
        // script 和 style 应被剥离
        assert!(!md.contains("console.log"));
        assert!(!md.contains("color:red"));
    }

    #[test]
    fn test_html_to_text_empty() {
        assert_eq!(html_to_text(""), "");
        assert_eq!(html_to_text("<html></html>"), "");
        assert_eq!(html_to_text("   "), "");
    }

    #[test]
    fn test_html_to_markdown_preserves_text_content() {
        let html = "<p>你好世界 Hello World 123</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("你好世界"));
        assert!(md.contains("Hello World"));
        assert!(md.contains("123"));
    }

    // ── web_fetch 工具注册和参数校验测试 ──

    #[tokio::test]
    async fn test_web_fetch_registered_with_format_param() {
        let registry = ToolRegistry::default();
        let tool = registry.get("web_fetch").unwrap();
        let params = &tool.parameters;
        // 验证 format 参数存在且为 enum
        let format_prop = params.get("properties")
            .and_then(|p| p.get("format"))
            .unwrap();
        assert_eq!(format_prop.get("type").and_then(|t| t.as_str()), Some("string"));
        let enum_vals: Vec<&str> = format_prop.get("enum")
            .and_then(|e| e.as_array())
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(enum_vals.contains(&"markdown"));
        assert!(enum_vals.contains(&"text"));
        assert!(enum_vals.contains(&"raw"));
    }

    #[tokio::test]
    async fn test_web_fetch_rejects_invalid_protocol() {
        let args = serde_json::json!({"url": "ftp://example.com"});
        let result = execute_web_fetch(&args, &ToolContext::default()).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("协议"));
    }

    #[tokio::test]
    async fn test_web_fetch_rejects_internal_address() {
        let args = serde_json::json!({"url": "http://127.0.0.1:8080"});
        let result = execute_web_fetch(&args, &ToolContext::default()).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("内网") || err.contains("localhost") || err.contains("127.0.0.1"));
    }

    #[tokio::test]
    async fn test_web_fetch_rejects_metadata_endpoint() {
        let args = serde_json::json!({"url": "http://169.254.169.254/latest/meta-data/"});
        let result = execute_web_fetch(&args, &ToolContext::default()).await;
        assert!(result.is_err());
    }

    // ── list_ollama_models 工具测试 ──

    #[tokio::test]
    async fn test_list_ollama_models_registered() {
        let registry = ToolRegistry::default();
        assert!(registry.get("list_ollama_models").is_some());
    }

    #[tokio::test]
    async fn test_list_ollama_models_rejects_non_localhost() {
        let args = serde_json::json!({"base_url": "http://example.com:11434"});
        let result = execute_list_ollama_models(&args, &ToolContext::default()).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("localhost"));
    }

    #[tokio::test]
    async fn test_list_ollama_models_accepts_localhost() {
        // 不应因参数校验失败（实际 Ollama 服务可能未运行，会返回 success 但提示不可达）
        let args = serde_json::json!({"base_url": "http://localhost:11434"});
        let result = execute_list_ollama_models(&args, &ToolContext::default()).await;
        assert!(result.is_ok(), "应通过参数校验: {:?}", result);
    }
}
