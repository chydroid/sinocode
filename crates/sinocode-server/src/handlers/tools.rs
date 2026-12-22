// =============================================================================
// SinoCode Server - 工具执行 Handler
// =============================================================================
// 处理工具列表查询和工具执行操作。
// =============================================================================

use crate::error::ApiError;
use crate::protocol::NegotiatedJson;
use crate::state::AppState;
use crate::types::{ExecuteToolRequest, ExecuteToolResponse, ToolInfo};
use axum::extract::{Path, State};
use axum::Json;
use sinocode_core::agent::{AgentLoop, SandboxVerdict};
use sinocode_tools::types::RiskLevel;

/// 列出可用工具
///
/// GET /api/tools
pub async fn list_tools(State(state): State<AppState>) -> Result<Json<Vec<ToolInfo>>, ApiError> {
    let executor = state.executor.read().await.clone();
    let tools = executor.registry().all();

    let tool_infos: Vec<ToolInfo> = tools
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            description: tool.description.clone(),
            category: format!("{:?}", tool.category),
            risk_level: format!("{:?}", tool.risk_level),
            parameters: tool.parameters.clone(),
            requires_approval: tool.requires_approval,
        })
        .collect();

    Ok(Json(tool_infos))
}

/// 执行工具
///
/// POST /api/tools/:name/execute
pub async fn execute_tool(
    State(state): State<AppState>,
    Path(tool_name): Path<String>,
    NegotiatedJson(req): NegotiatedJson<ExecuteToolRequest>,
) -> Result<Json<ExecuteToolResponse>, ApiError> {
    // 检查工具是否存在（先 clone Arc 再取表，不持读锁做后续异步执行）
    let executor = state.executor.read().await.clone();
    let tool = executor
        .registry()
        .get(&tool_name)
        .ok_or_else(|| ApiError::tool_not_found(&tool_name))?;

    // 安全：HTTP 端点仅允许低风险（只读）工具直接执行
    // 中风险及以上工具（write_file、edit_file、web_fetch 等）需通过对话流程的沙箱检查
    if tool.risk_level > RiskLevel::Low {
        return Err(ApiError::forbidden(format!(
            "工具 '{}' 为{}风险操作，HTTP 端点仅允许低风险工具，请通过对话流程调用",
            tool_name,
            match tool.risk_level {
                RiskLevel::Medium => "中",
                RiskLevel::High => "高",
                RiskLevel::Dangerous => "危险",
                _ => "未知",
            }
        )));
    }

    // 安全（审计 #4）：低风险不等于可绕过沙箱。HTTP 端点必须走与
    // CLI/TUI/GUI 及 /api/files/* 同一份共享判定：受保护文件（.env 等）、
    // 严格模式下的越界路径、危险命令等都在此处被拦。HTTP 无交互审批通道，
    // Ask 与 Hard 一律按拒绝处理。
    match AgentLoop::check_sandbox_for_tool(
        executor.as_ref(),
        &state.sandbox_guard,
        &tool_name,
        &req.arguments,
    )
    .await
    {
        SandboxVerdict::Allow => {}
        SandboxVerdict::Ask(reason) | SandboxVerdict::Hard(reason) => {
            return Err(ApiError::forbidden(format!(
                "沙箱策略拒绝执行工具 '{}': {}",
                tool_name, reason
            )));
        }
    }

    // 执行工具
    let result = executor
        .execute(&tool_name, &req.arguments)
        .await
        .map_err(|e| ApiError::tool_execution_failed(e.to_string()))?;

    Ok(Json(ExecuteToolResponse {
        success: result.success,
        content: result.content,
        error: result.error,
        duration_ms: result.duration_ms,
    }))
}
