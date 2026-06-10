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
use crate::registry::ToolRegistry;
use crate::types::{RiskLevel, ToolContext, ToolExecutionResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// 工具执行器
///
/// 接收工具调用请求，在安全沙箱中执行工具，返回执行结果。
pub struct ToolExecutor {
    /// 工具注册表
    registry: Arc<ToolRegistry>,

    /// 执行上下文
    context: ToolContext,
}

impl ToolExecutor {
    /// 创建新的工具执行器
    pub fn new(registry: Arc<ToolRegistry>, context: ToolContext) -> Self {
        Self { registry, context }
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

        // 1. 查找工具
        let tool = self
            .registry
            .get(tool_name)
            .ok_or_else(|| ToolError::ToolNotFound(tool_name.to_string()))?;

        // 2. Plan Mode 检查：只允许只读操作
        if self.context.plan_mode && tool.risk_level > RiskLevel::Low {
            return Err(ToolError::PermissionDenied(format!(
                "Plan Mode 下不允许执行 '{}'（风险等级: {:?}）",
                tool_name, tool.risk_level
            )));
        }

        // 3. 风险等级检查
        if tool.requires_approval && !self.context.skip_approval {
            return Err(ToolError::RequiresApproval(format!(
                "工具 '{}' 需要审批才能执行",
                tool_name
            )));
        }

        tracing::debug!("执行工具: {} (参数: {})", tool_name, args);

        // 4. 分发执行工具
        let result = match_tool_and_execute(tool_name, args, &self.context).await?;

        let duration = start.elapsed().as_millis() as u64;
        let result = result.with_duration(duration);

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
                .unwrap_or(true)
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
        "task" => execute_task(args, context).await,
        "git_diff" => execute_git_diff(args, context).await,
        "git_status" => execute_git_status(args, context).await,
        "web_search" => execute_web_search(args, context).await,
        "web_fetch" => execute_web_fetch(args, context).await,
        "ask_user" => execute_ask_user(args, context).await,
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

    // 拒绝路径遍历（.. 组件）
    let path_str = path.to_string_lossy();
    if path_str.contains("..") {
        return Err(ToolError::PermissionDenied(format!(
            "路径遍历不允许: {}",
            file_path
        )));
    }

    // Windows 上额外检查反斜杠路径遍历和绝对路径
    #[cfg(target_os = "windows")]
    {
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

/// 截断过长的输出，防止浪费 Token
fn truncate_output(output: &str, max_chars: usize) -> String {
    if output.len() <= max_chars {
        output.to_string()
    } else {
        format!(
            "{}...\n[输出已截断，原始长度: {} 字符]",
            &output[..max_chars],
            output.len()
        )
    }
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

    let full_path = resolve_path(file_path, context)?;

    // 读取文件内容
    let content = tokio::fs::read_to_string(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    // 支持 offset/limit 按行读取
    let offset = get_optional_u64_arg(args, "offset").unwrap_or(0) as usize;
    let limit = get_optional_u64_arg(args, "limit");

    let result_content = if offset > 0 || limit.is_some() {
        let lines: Vec<&str> = content.lines().collect();
        let start = offset.min(lines.len());
        let end = match limit {
            Some(l) => (start + l as usize).min(lines.len()),
            None => lines.len(),
        };
        lines[start..end].join("\n")
    } else {
        content
    };

    // 检查文件大小限制
    let result_content = if context.max_file_read_size > 0
        && result_content.len() > context.max_file_read_size
    {
        let mut truncated = result_content[..context.max_file_read_size].to_string();
        truncated.push_str("\n\n[文件过大，已截断]");
        truncated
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
/// 参数: file_path (必须), old_str (必须), new_str (必须)
/// old_str 必须唯一匹配，否则报错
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
    let new_str = get_string_arg(args, "new_str").map_err(|_| ToolError::InvalidArguments {
        tool: "edit_file".to_string(),
        message: "缺少必需参数 new_str".to_string(),
    })?;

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
    if match_count == 0 {
        return Err(ToolError::ExecutionFailed {
            tool: "edit_file".to_string(),
            message: format!("在文件 '{}' 中未找到要替换的内容", full_path.display()),
        });
    }
    if match_count > 1 {
        return Err(ToolError::ExecutionFailed {
            tool: "edit_file".to_string(),
            message: format!(
                "在文件 '{}' 中找到 {} 处匹配，old_str 必须唯一匹配",
                full_path.display(),
                match_count
            ),
        });
    }

    // 执行替换
    let new_content = content.replacen(old_str, new_str, 1);

    // 写回文件
    tokio::fs::write(&full_path, &new_content).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "edit_file".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    Ok(ToolExecutionResult::success(
        "edit_file",
        format!("成功编辑文件: {} (替换了 1 处)", full_path.display()),
    ))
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

    // 构建完整的 glob 模式路径
    let full_pattern = if pattern.starts_with('/') || pattern.starts_with('\\') {
        pattern.to_string()
    } else {
        let dir_str = search_dir.to_string_lossy();
        // 处理路径分隔符，确保 Windows 兼容
        format!("{}{}{}", dir_str, std::path::MAIN_SEPARATOR, pattern)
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
/// 递归搜索目录中的文件内容，支持简单字符串匹配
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

    let file_glob = get_optional_string_arg(args, "glob").unwrap_or("**/*");

    // 构建 glob 模式用于筛选文件
    let full_glob = if file_glob.starts_with('/') || file_glob.starts_with('\\') {
        file_glob.to_string()
    } else {
        let dir_str = search_dir.to_string_lossy();
        format!("{}{}{}", dir_str, std::path::MAIN_SEPARATOR, file_glob)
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
    "del /s /q C:\\",
    "format ",
    "shutdown",
    "reboot",
    "mkfs",
    "dd if=",
    ":(){ :|:& };:",
    "chmod -R 777 /",
    "chown -R",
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

    // 模式匹配：管道到 shell
    if cmd_trimmed.contains("| sh") || cmd_trimmed.contains("| bash") || cmd_trimmed.contains("| zsh") {
        return true;
    }

    // 模式匹配：重定向到关键系统文件
    if cmd_trimmed.contains("> /etc/") || cmd_trimmed.contains(">> /etc/") {
        return true;
    }

    // 模式匹配：curl/wget 管道到 shell（远程代码执行）
    if (cmd_trimmed.contains("curl") || cmd_trimmed.contains("wget"))
        && (cmd_trimmed.contains("| sh") || cmd_trimmed.contains("| bash"))
    {
        return true;
    }

    false
}

/// 执行 run_command：执行 shell 命令
///
/// 参数: command (必须), cwd (可选), timeout_ms (可选)
///
/// 当 OS 级沙箱启用时，使用沙箱执行命令以实现 OS 级隔离；
/// 否则使用常规的 shell 命令执行。
async fn execute_run_command(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let command = get_string_arg(args, "command").map_err(|_| ToolError::InvalidArguments {
        tool: "run_command".to_string(),
        message: "缺少必需参数 command".to_string(),
    })?;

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

    let mut cmd = tokio::process::Command::new(shell);
    cmd.arg(shell_arg)
        .arg(command)
        .current_dir(&cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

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

    let stdout = truncate_output(&String::from_utf8_lossy(&output.stdout), 50000);
    let stderr = truncate_output(&String::from_utf8_lossy(&output.stderr), 10000);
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
    let description = get_string_arg(args, "description").map_err(|_| ToolError::InvalidArguments {
        tool: "task".to_string(),
        message: "缺少必需参数 description".to_string(),
    })?;
    let prompt = get_string_arg(args, "prompt").map_err(|_| ToolError::InvalidArguments {
        tool: "task".to_string(),
        message: "缺少必需参数 prompt".to_string(),
    })?;
    let agent_type = get_optional_string_arg(args, "agent_type").unwrap_or("general");

    // 占位实现：返回提示信息，实际执行由 cncoder-core 的 AgentLoop 拦截处理
    Ok(ToolExecutionResult::success(
        "task",
        format!(
            "子代理任务已接收 [type={}]: {} - {}",
            agent_type, description, prompt
        ),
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
            truncate_output(&stdout, 50000)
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
    // 简化实现：返回提示信息
    Ok(ToolExecutionResult::success(
        "web_search",
        format!("Web 搜索功能需要配置搜索 API。查询: {}", query),
    ))
}

/// 执行 web_fetch：获取网页内容
///
/// 参数: url (必须)
async fn execute_web_fetch(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let url = get_string_arg(args, "url").map_err(|_| ToolError::InvalidArguments {
        tool: "web_fetch".to_string(),
        message: "缺少必需参数 url".to_string(),
    })?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "web_fetch".to_string(),
            message: format!("创建 HTTP 客户端失败: {}", e),
        })?;
    let response = client.get(url).send().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "web_fetch".to_string(),
        message: format!("请求失败: {}", e),
    })?;
    let content = response.text().await.map_err(|e| ToolError::ExecutionFailed {
        tool: "web_fetch".to_string(),
        message: format!("读取响应失败: {}", e),
    })?;
    Ok(ToolExecutionResult::success(
        "web_fetch",
        truncate_output(&content, 50000),
    ))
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
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;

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
        }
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
        assert_eq!(result.content.unwrap(), "hello world\nline 2\nline 3");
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
        assert_eq!(result.content.unwrap(), "line 2\nline 3");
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
            .await;

        assert!(result.is_err());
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
}
