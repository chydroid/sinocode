// =============================================================================
// CnCoder Core - 类型转换实现
// =============================================================================
// 统一 Tool/McpTool → ToolDefinition 的转换逻辑，
// 消除各处重复的内联映射代码。
// =============================================================================

use cncoder_models::types::{FunctionDefinition, ToolDefinition};
use cncoder_tools::mcp::McpTool;
use cncoder_tools::types::Tool;

/// 将内置工具转换为模型工具定义
///
/// 统一 Tool → ToolDefinition 的转换逻辑，
/// 消除各处重复的内联映射代码。
///
/// 注意：部分严格校验的 API（如 DeepSeek）要求 parameters 必须是
/// `type: "object"` 的 JSON Schema。当工具未定义参数（空对象 `{}`）时，
/// 此处自动补全为标准的空 object schema，避免 HTTP 400 错误。
pub fn tool_to_definition(tool: &Tool) -> ToolDefinition {
    // 如果 parameters 为空对象（{}），补全为标准 object schema
    let parameters = if tool.parameters.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    } else {
        tool.parameters.clone()
    };
    ToolDefinition {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters,
        },
        cache_control: None,
    }
}

/// 将 MCP 工具转换为模型工具定义
///
/// 将 MCP 服务器提供的工具定义转换为模型可识别的格式。
pub fn mcp_tool_to_definition(mcp: &McpTool) -> ToolDefinition {
    ToolDefinition {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: mcp.name.clone(),
            description: mcp.description.clone(),
            parameters: mcp.input_schema.clone(),
        },
        cache_control: None,
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_to_definition() {
        let tool = Tool::new(
            "file_read",
            "读取文件内容",
            cncoder_tools::types::ToolCategory::FileSystem,
            cncoder_tools::types::RiskLevel::Low,
        );

        let def = tool_to_definition(&tool);
        assert_eq!(def.tool_type, "function");
        assert_eq!(def.function.name, "file_read");
        assert_eq!(def.function.description, "读取文件内容");
        assert!(def.cache_control.is_none());
    }

    #[test]
    fn test_mcp_tool_to_definition() {
        let mcp = McpTool {
            name: "mcp_search".to_string(),
            description: "MCP 搜索工具".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"}
                }
            }),
        };

        let def = mcp_tool_to_definition(&mcp);
        assert_eq!(def.tool_type, "function");
        assert_eq!(def.function.name, "mcp_search");
        assert_eq!(def.function.description, "MCP 搜索工具");
        assert!(def.cache_control.is_none());
    }
}
