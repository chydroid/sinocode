// =============================================================================
// CnCoder Core - 类型转换实现
// =============================================================================
// 统一 Tool/McpTool → ToolDefinition 的转换逻辑，
// 消除各处重复的内联映射代码。
// =============================================================================

use cncoder_models::types::{FunctionDefinition, ToolDefinition};
use cncoder_tools::mcp::McpTool;
use cncoder_tools::types::Tool;

/// intent 字段的描述文本（借鉴 jcode `TOOL_INTENT_DESCRIPTION`）
///
/// intent 是模型生成的短自然语言标签，解释本次工具调用的目的，
/// 用于 UI 紧凑展示（如显示"查找 main 函数"而非完整 grep 命令）。
pub const TOOL_INTENT_DESCRIPTION: &str = concat!(
    "Short natural-language label explaining why this tool call is being made. ",
    "Used for compact UI display only. Required on every call; do not use this instead of required tool parameters."
);

/// 在工具参数 schema 中注入 `intent` 必填字段（借鉴 jcode `ensure_intent_in_schema`）
///
/// **设计意图**：集中给所有工具（包括 MCP 代理工具）的参数 schema 添加共享的
/// `intent` 属性并标记为必填，无需每个工具单独 wiring。
///
/// **处理逻辑**：
/// 1. 仅处理 object 形状的 schema（`type == "object"` 或含 `properties` 字段）
/// 2. 在 `properties` 中插入 `intent` 字段（若已存在则保留原值）
/// 3. 在 `required` 数组中追加 `"intent"`（去重）
fn ensure_intent_in_schema(mut schema: serde_json::Value) -> serde_json::Value {
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    // 仅处理 object 形状的 schema
    let is_object_schema = object
        .get("type")
        .and_then(|t| t.as_str())
        .map(|t| t == "object")
        .unwrap_or_else(|| object.contains_key("properties"));
    if !is_object_schema {
        return schema;
    }

    // 在 properties 中插入 intent 字段（若已存在则保留原值）
    let properties = object
        .entry("properties")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(properties) = properties.as_object_mut() {
        properties
            .entry("intent")
            .or_insert_with(|| {
                serde_json::json!({
                    "type": "string",
                    "description": TOOL_INTENT_DESCRIPTION,
                })
            });
    } else {
        return schema;
    }

    // 在 required 数组中追加 "intent"（去重）
    match object.get_mut("required") {
        Some(serde_json::Value::Array(required)) => {
            if !required.iter().any(|v| v.as_str() == Some("intent")) {
                required.push(serde_json::Value::String("intent".to_string()));
            }
        }
        _ => {
            object.insert(
                "required".to_string(),
                serde_json::Value::Array(vec![serde_json::Value::String("intent".to_string())]),
            );
        }
    }

    schema
}

/// 将内置工具转换为模型工具定义
///
/// 统一 Tool → ToolDefinition 的转换逻辑，
/// 消除各处重复的内联映射代码。
///
/// 注意：部分严格校验的 API（如 DeepSeek）要求 parameters 必须是
/// `type: "object"` 的 JSON Schema。当工具未定义参数（空对象 `{}`）时，
/// 此处自动补全为标准的空 object schema，避免 HTTP 400 错误。
///
/// JC-IDEA-005 借鉴：调用 `ensure_intent_in_schema` 为所有工具注入
/// `intent` 必填字段，用于前端紧凑展示工具调用意图。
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
    // JC-IDEA-005：注入 intent 必填字段
    let parameters = ensure_intent_in_schema(parameters);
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
///
/// JC-IDEA-005 借鉴：同样调用 `ensure_intent_in_schema` 注入 intent 字段，
/// 确保 MCP 工具也支持紧凑 UI 展示。
pub fn mcp_tool_to_definition(mcp: &McpTool) -> ToolDefinition {
    // JC-IDEA-005：注入 intent 必填字段
    let parameters = ensure_intent_in_schema(mcp.input_schema.clone());
    ToolDefinition {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: mcp.name.clone(),
            description: mcp.description.clone(),
            parameters,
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

    /// JC-IDEA-005 测试：验证 intent 字段注入到已有 required 数组
    #[test]
    fn test_ensure_intent_adds_to_existing_required() {
        let tool = Tool::new(
            "test_intent_existing",
            "测试",
            cncoder_tools::types::ToolCategory::FileSystem,
            cncoder_tools::types::RiskLevel::Low,
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"}
            },
            "required": ["path"]
        }));

        let def = tool_to_definition(&tool);
        let params = &def.function.parameters;
        // intent 应在 properties 中
        assert!(params["properties"]["intent"].is_object());
        // intent 应在 required 中，且 path 仍保留
        let required: Vec<&str> = params["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(required.contains(&"path"), "原有 required 应保留");
        assert!(required.contains(&"intent"), "intent 应被添加到 required");
    }

    /// JC-IDEA-005 测试：验证 intent 字段在无 required 数组时新建
    #[test]
    fn test_ensure_intent_creates_required_when_missing() {
        let tool = Tool::new(
            "test_intent_missing_req",
            "测试",
            cncoder_tools::types::ToolCategory::FileSystem,
            cncoder_tools::types::RiskLevel::Low,
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"}
            }
        }));

        let def = tool_to_definition(&tool);
        let required: Vec<&str> = def.function.parameters["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(required, vec!["intent"]);
    }

    /// JC-IDEA-005 测试：空参数工具也应注入 intent
    #[test]
    fn test_ensure_intent_on_empty_params() {
        let tool = Tool::new(
            "test_intent_empty",
            "测试",
            cncoder_tools::types::ToolCategory::FileSystem,
            cncoder_tools::types::RiskLevel::Low,
        );

        let def = tool_to_definition(&tool);
        assert!(def.function.parameters["properties"]["intent"].is_object());
        assert!(def.function.parameters["required"].is_array());
    }

    /// JC-IDEA-005 测试：已有 intent 属性时不覆盖自定义描述
    #[test]
    fn test_ensure_intent_preserves_existing() {
        let tool = Tool::new(
            "test_intent_preserve",
            "测试",
            cncoder_tools::types::ToolCategory::FileSystem,
            cncoder_tools::types::RiskLevel::Low,
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "intent": {"type": "string", "description": "自定义描述"}
            }
        }));

        let def = tool_to_definition(&tool);
        // 自定义描述应被保留
        assert_eq!(
            def.function.parameters["properties"]["intent"]["description"].as_str().unwrap(),
            "自定义描述"
        );
    }
}
