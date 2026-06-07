// =============================================================================
// CnCoder Server - 工具执行 Handler
// =============================================================================
// 处理工具列表查询和工具执行操作。
// =============================================================================

use crate::error::ApiError;
use crate::state::AppState;
use crate::types::{ExecuteToolRequest, ExecuteToolResponse, ToolInfo};
use axum::extract::{Path, State};
use axum::Json;

/// 列出可用工具
///
/// GET /api/tools
pub async fn list_tools(
    State(state): State<AppState>,
) -> Result<Json<Vec<ToolInfo>>, ApiError> {
    let tools = state.executor.registry().all();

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
    Json(req): Json<ExecuteToolRequest>,
) -> Result<Json<ExecuteToolResponse>, ApiError> {
    // 检查工具是否存在
    if !state.executor.registry().contains(&tool_name) {
        return Err(ApiError::tool_not_found(&tool_name));
    }

    // 执行工具
    let result = state
        .executor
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
