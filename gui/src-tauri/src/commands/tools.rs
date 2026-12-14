// =============================================================================
// Tauri Commands - 工具
// =============================================================================

use std::sync::Arc;

use sinocode_sandbox::permission::{OperationRequest, OperationType, RiskLevel};

use crate::dto::*;
use crate::AppState;

/// 列出工具
#[tauri::command]
pub(crate) fn list_tools(state: tauri::State<'_, Arc<AppState>>) -> Vec<ToolInfo> {
    state
        .executor
        .registry()
        .all()
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
            risk_level: format!("{:?}", tool.risk_level),
            category: format!("{:?}", tool.category),
            permission_policy: format!("{:?}", tool.permission_policy),
        })
        .collect()
}

/// 列出可用工具（带权限策略信息）
#[tauri::command]
pub(crate) async fn list_available_tools(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ToolInfo>, String> {
    let registry = state.executor.registry();
    let tools: Vec<ToolInfo> = registry
        .all()
        .iter()
        .map(|t| ToolInfo {
            name: t.name.clone(),
            description: t.description.clone(),
            parameters: t.parameters.clone(),
            risk_level: format!("{:?}", t.risk_level),
            category: format!("{:?}", t.category),
            permission_policy: format!("{:?}", t.permission_policy),
        })
        .collect();
    Ok(tools)
}

/// 将工具调用映射为沙箱操作请求（用于审计日志和权限检查）
///
/// 根据工具名和参数推断操作类型和风险等级：
/// - 读类工具（read_file/search_files/list_files 等）→ FileRead, Low
/// - 写类工具（write_file/edit_file/notebook_edit 等）→ FileWrite, Medium
/// - 删除类工具（delete_file）→ FileDelete, High
/// - 命令类工具（run_command/bash/shell）→ CommandExecute, High
/// - MCP 工具 → CommandExecute, Medium（无法预知副作用）
/// - 其他 → CommandExecute, Medium
pub(crate) fn map_tool_to_operation(tool_name: &str, args: &serde_json::Value) -> OperationRequest {
    let target = args
        .get("file_path")
        .or_else(|| args.get("path"))
        .or_else(|| args.get("command"))
        .or_else(|| args.get("pattern"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (operation, risk_level) = match tool_name {
        // 读类工具
        "read_file" | "search_files" | "search_content" | "list_files" | "list_directory"
        | "glob" | "grep" | "find" | "view_file" | "cat" | "head" | "tail" => {
            (OperationType::FileRead, RiskLevel::Low)
        }
        // 写类工具
        // v1.0.655：write_file 收编进 edit_file，保留 write_file 作为历史别名匹配
        // （resolve_tool_name 归一后只会看到 edit_file，此处保留 write_file 仅为
        // 防御性兜底——若某条路径漏归一，仍能被本 match 捕获）。
        "write_file" | "edit_file" | "notebook_edit" | "create_file" | "append_file"
        | "move_file" | "copy_file" | "rename_file" | "mkdir" | "mkdir_p" => {
            (OperationType::FileWrite, RiskLevel::Medium)
        }
        // 删除类工具
        "delete_file" | "remove" | "rmdir" => (OperationType::FileDelete, RiskLevel::High),
        // 命令类工具
        "run_command" | "bash" | "shell" | "execute" | "exec" => {
            (OperationType::CommandExecute, RiskLevel::High)
        }
        // MCP 工具：无法预知副作用，默认 Medium
        _ if tool_name.starts_with("mcp__") => (OperationType::CommandExecute, RiskLevel::Medium),
        // 其他工具
        _ => (OperationType::CommandExecute, RiskLevel::Medium),
    };

    OperationRequest::new(operation, target, risk_level)
}

/// 执行工具
#[tauri::command]
pub(crate) async fn execute_tool(
    state: tauri::State<'_, Arc<AppState>>,
    request: ExecuteToolRequest,
) -> Result<ExecuteToolResponse, String> {
    // R15-F4: AgentMode 工具白名单强制检查
    // Plan/Review/Compose 模式下，只允许白名单内的工具执行
    {
        let mode_state = state.mode_state.read().await;
        let current_mode = mode_state.current;
        if !current_mode.is_tool_allowed(&request.tool_name) {
            return Err(format!(
                "当前模式 {:?} 不允许执行工具 '{}'（仅允许: {:?}）",
                current_mode,
                request.tool_name,
                current_mode.tool_whitelist()
            ));
        }
    }

    // A2/A6: 执行前权限预检查 + 审计日志
    // 1. 执行器层面的权限预检查（危险命令、路径安全、受保护文件、Plan Mode 等）
    //    与 AgentLoop 保持一致（agent.rs:5742），避免 GUI 直接执行绕过安全检查
    if let Some(reason) = state
        .executor
        .check_permission(&request.tool_name, &request.arguments)
    {
        // 记录被拒绝的审计日志
        let op_request = map_tool_to_operation(&request.tool_name, &request.arguments);
        let mut guard = state.sandbox_guard.write().await;
        let _ = guard.guard_operation(op_request).await; // 审计日志记录（即使被拒绝也记录）
        return Err(format!("权限拒绝: {}", reason));
    }

    // 2. 沙箱守卫审计日志（记录允许的操作）
    {
        let op_request = map_tool_to_operation(&request.tool_name, &request.arguments);
        let mut guard = state.sandbox_guard.write().await;
        if let Err(e) = guard.guard_operation(op_request).await {
            return Err(format!("沙箱安全检查失败: {}", e));
        }
    }

    // 审计日志：GUI 直接执行工具不经过 agent run 结束时的统一 flush，
    // 这里立即落盘，避免用户随后关闭窗口时低风险条目随内存一起丢失。
    if let Err(e) = state.sandbox_guard.read().await.flush_audit().await {
        tracing::warn!("GUI 直接执行工具：审计日志落盘失败: {}", e);
    }

    let result = state
        .executor
        .execute(&request.tool_name, &request.arguments)
        .await
        .map_err(|e| e.to_string())?;

    let content = result.content.unwrap_or_default();
    let result_value = serde_json::from_str::<serde_json::Value>(&content)
        .unwrap_or(serde_json::Value::String(content));

    Ok(ExecuteToolResponse {
        result: result_value,
        success: result.success,
    })
}
