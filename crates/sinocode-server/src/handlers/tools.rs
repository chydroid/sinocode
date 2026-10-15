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
use sinocode_tools::types::RiskLevel;

/// 列出可用工具
///
/// GET /api/tools
pub async fn list_tools(State(state): State<AppState>) -> Result<Json<Vec<ToolInfo>>, ApiError> {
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
    NegotiatedJson(req): NegotiatedJson<ExecuteToolRequest>,
) -> Result<Json<ExecuteToolResponse>, ApiError> {
    // 检查工具是否存在
    let tool = state
        .executor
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
