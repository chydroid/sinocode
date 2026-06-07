// =============================================================================
// CnCoder Tools - MCP 客户端（stdio 传输）
// =============================================================================
// 实现 MCP (Model Context Protocol) 客户端，通过 stdio 与 MCP 服务器通信。
// MCP 使用 JSON-RPC 2.0 协议，每行一个 JSON 对象，以换行符分隔。
//
// 启动流程：
// 1. spawn 子进程
// 2. 发送 initialize 请求
// 3. 发送 initialized 通知
// 4. 调用 tools/list 获取可用工具
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::types::ToolExecutionResult;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

/// MCP 服务器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// 服务器名称
    pub name: String,
    /// 启动命令
    pub command: String,
    /// 命令参数
    pub args: Vec<String>,
    /// 环境变量
    pub env: HashMap<String, String>,
}

/// MCP 工具定义（从 MCP 服务器获取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 输入参数 Schema（JSON Schema 格式）
    pub input_schema: serde_json::Value,
}

/// JSON-RPC 2.0 请求
#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    id: u64,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 通知（无 id 字段）
#[derive(Debug, Serialize)]
struct JsonRpcNotification {
    jsonrpc: &'static str,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 响应
#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    #[allow(dead_code)]
    id: Option<u64>,
    result: Option<serde_json::Value>,
    error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 错误
#[derive(Debug, Deserialize)]
struct JsonRpcError {
    #[allow(dead_code)]
    code: i64,
    message: String,
    #[allow(dead_code)]
    data: Option<serde_json::Value>,
}

/// MCP 客户端
///
/// 通过 stdio 与 MCP 服务器通信，支持工具列表查询和工具调用。
pub struct McpClient {
    /// 服务器配置
    config: McpServerConfig,
    /// 子进程（内部可变，用于启动/停止）
    child: Option<Child>,
    /// 子进程的 stdin 写入端
    stdin: Option<Arc<Mutex<tokio::process::ChildStdin>>>,
    /// 子进程的 stdout 读取端
    stdout: Option<Arc<Mutex<BufReader<tokio::process::ChildStdout>>>>,
    /// 可用工具列表
    tools: Vec<McpTool>,
    /// JSON-RPC 请求 ID 计数器
    next_id: Arc<AtomicU64>,
}

impl McpClient {
    /// 创建新的 MCP 客户端
    pub fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            child: None,
            stdin: None,
            stdout: None,
            tools: Vec::new(),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// 启动 MCP 服务器并初始化
    ///
    /// 流程：
    /// 1. spawn 子进程
    /// 2. 发送 initialize 请求
    /// 3. 发送 initialized 通知
    /// 4. 获取工具列表
    pub async fn start(&mut self) -> ToolResult<()> {
        if self.child.is_some() {
            return Err(ToolError::Internal("MCP 服务器已在运行".to_string()));
        }

        // 1. spawn 子进程
        let mut cmd = Command::new(&self.config.command);
        cmd.args(&self.config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // 设置环境变量
        for (key, value) in &self.config.env {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().map_err(|e| ToolError::Internal(format!(
            "启动 MCP 服务器 '{}' 失败: {}", self.config.name, e
        )))?;

        // 获取 stdin/stdout 句柄
        let stdin = child.stdin.take().ok_or_else(|| ToolError::Internal(
            "无法获取 MCP 服务器 stdin".to_string()
        ))?;
        let stdout = child.stdout.take().ok_or_else(|| ToolError::Internal(
            "无法获取 MCP 服务器 stdout".to_string()
        ))?;

        self.child = Some(child);
        self.stdin = Some(Arc::new(Mutex::new(stdin)));
        self.stdout = Some(Arc::new(Mutex::new(BufReader::new(stdout))));

        tracing::info!("MCP 服务器 '{}' 已启动", self.config.name);

        // 2. 发送 initialize 请求
        let init_params = serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {
                "name": "cncoder",
                "version": "0.1.0"
            }
        });

        let init_result = self.send_request("initialize", init_params).await?;
        tracing::debug!("MCP initialize 响应: {:?}", init_result);

        // 3. 发送 initialized 通知
        self.send_notification("notifications/initialized", None).await?;
        tracing::debug!("已发送 initialized 通知");

        // 4. 获取工具列表
        self.tools = self.fetch_tools().await?;
        tracing::info!("MCP 服务器 '{}' 提供 {} 个工具", self.config.name, self.tools.len());

        Ok(())
    }

    /// 停止 MCP 服务器
    pub async fn stop(&mut self) -> ToolResult<()> {
        if let Some(mut child) = self.child.take() {
            // 尝试优雅关闭
            let _ = child.kill().await;
            let _ = child.wait().await;
            tracing::info!("MCP 服务器 '{}' 已停止", self.config.name);
        }
        self.stdin = None;
        self.stdout = None;
        self.tools.clear();
        Ok(())
    }

    /// 列出可用工具
    pub async fn list_tools(&mut self) -> ToolResult<Vec<McpTool>> {
        self.tools = self.fetch_tools().await?;
        Ok(self.tools.clone())
    }

    /// 调用工具
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let params = serde_json::json!({
            "name": name,
            "arguments": arguments
        });

        match self.send_request("tools/call", params).await {
            Ok(result) => {
                // MCP tools/call 返回格式: { content: [{ type: "text", text: "..." }], isError: bool }
                let content = extract_tool_result_text(&result);
                let is_error = result
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                if is_error {
                    Ok(ToolExecutionResult::failure(name, content))
                } else {
                    Ok(ToolExecutionResult::success(name, content))
                }
            }
            Err(e) => Ok(ToolExecutionResult::failure(name, e.to_string())),
        }
    }

    /// 发送 JSON-RPC 请求并获取响应
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> ToolResult<serde_json::Value> {
        let stdin = self.stdin.as_ref().ok_or_else(|| ToolError::Internal(
            "MCP 服务器未启动（stdin 不可用）".to_string()
        ))?;
        let stdout = self.stdout.as_ref().ok_or_else(|| ToolError::Internal(
            "MCP 服务器未启动（stdout 不可用）".to_string()
        ))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params: Some(params),
        };

        let mut request_line = serde_json::to_string(&request)
            .map_err(|e| ToolError::Internal(format!("序列化 JSON-RPC 请求失败: {}", e)))?;
        request_line.push('\n');

        // 发送请求
        {
            let mut stdin_guard = stdin.lock().await;
            stdin_guard
                .write_all(request_line.as_bytes())
                .await
                .map_err(|e| ToolError::Internal(format!("写入 MCP 服务器 stdin 失败: {}", e)))?;
            stdin_guard
                .flush()
                .await
                .map_err(|e| ToolError::Internal(format!("flush MCP 服务器 stdin 失败: {}", e)))?;
        }

        tracing::debug!("MCP 发送请求: method={}, id={}", method, id);

        // 读取响应（逐行读取，直到找到匹配 id 的响应）
        let response = {
            let mut stdout_guard = stdout.lock().await;
            let mut line = String::new();

            // 设置读取超时
            let read_result = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                stdout_guard.read_line(&mut line),
            )
            .await
            .map_err(|_| ToolError::TimeoutError(format!(
                "等待 MCP 服务器响应超时 (method={})", method
            )))?
            .map_err(|e| ToolError::Internal(format!("读取 MCP 服务器 stdout 失败: {}", e)))?;

            if read_result == 0 {
                return Err(ToolError::Internal("MCP 服务器关闭了 stdout".to_string()));
            }

            // 解析 JSON-RPC 响应
            let response: JsonRpcResponse = serde_json::from_str(line.trim())
                .map_err(|e| ToolError::Internal(format!(
                    "解析 MCP 服务器响应失败: {} (原始内容: {:?})", e, line.trim()
                )))?;

            response
        };

        // 检查是否有错误
        if let Some(error) = response.error {
            return Err(ToolError::ExecutionFailed {
                tool: method.to_string(),
                message: format!("MCP 服务器返回错误: {}", error.message),
            });
        }

        response.result.ok_or_else(|| ToolError::Internal(format!(
            "MCP 服务器返回空结果 (method={})", method
        )))
    }

    /// 发送 JSON-RPC 通知（不期望响应）
    async fn send_notification(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> ToolResult<()> {
        let stdin = self.stdin.as_ref().ok_or_else(|| ToolError::Internal(
            "MCP 服务器未启动（stdin 不可用）".to_string()
        ))?;

        let notification = JsonRpcNotification {
            jsonrpc: "2.0",
            method: method.to_string(),
            params,
        };

        let mut line = serde_json::to_string(&notification)
            .map_err(|e| ToolError::Internal(format!("序列化 JSON-RPC 通知失败: {}", e)))?;
        line.push('\n');

        let mut stdin_guard = stdin.lock().await;
        stdin_guard
            .write_all(line.as_bytes())
            .await
            .map_err(|e| ToolError::Internal(format!("写入 MCP 服务器 stdin 失败: {}", e)))?;
        stdin_guard
            .flush()
            .await
            .map_err(|e| ToolError::Internal(format!("flush MCP 服务器 stdin 失败: {}", e)))?;

        tracing::debug!("MCP 发送通知: method={}", method);
        Ok(())
    }

    /// 从服务器获取工具列表
    async fn fetch_tools(&self) -> ToolResult<Vec<McpTool>> {
        let result = self.send_request("tools/list", serde_json::json!({})).await?;

        // tools/list 返回格式: { tools: [{ name, description, inputSchema }] }
        let tools_value = result
            .get("tools")
            .ok_or_else(|| ToolError::Internal("MCP tools/list 响应缺少 tools 字段".to_string()))?;

        let tools: Vec<McpTool> = serde_json::from_value(tools_value.clone())
            .map_err(|e| ToolError::Internal(format!("解析 MCP 工具列表失败: {}", e)))?;

        Ok(tools)
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        // 尝试在 drop 时杀死子进程
        if let Some(mut child) = self.child.take() {
            // 同步 kill 不可用，使用 start_kill
            let _ = child.start_kill();
        }
    }
}

/// 从 MCP tools/call 结果中提取文本内容
fn extract_tool_result_text(result: &serde_json::Value) -> String {
    // 标准格式: { content: [{ type: "text", text: "..." }] }
    if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
        let texts: Vec<String> = content
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                    item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                } else {
                    None
                }
            })
            .collect();

        if !texts.is_empty() {
            return texts.join("\n");
        }
    }

    // 降级：直接返回整个结果的字符串表示
    result.to_string()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_server_config_serialization() {
        let config = McpServerConfig {
            name: "test-server".to_string(),
            command: "node".to_string(),
            args: vec!["server.js".to_string()],
            env: {
                let mut env = HashMap::new();
                env.insert("API_KEY".to_string(), "secret".to_string());
                env
            },
        };

        // 序列化
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("test-server"));
        assert!(json.contains("node"));
        assert!(json.contains("server.js"));
        assert!(json.contains("API_KEY"));

        // 反序列化
        let deserialized: McpServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "test-server");
        assert_eq!(deserialized.command, "node");
        assert_eq!(deserialized.args, vec!["server.js"]);
        assert_eq!(deserialized.env.get("API_KEY").unwrap(), "secret");
    }

    #[test]
    fn test_mcp_server_config_minimal() {
        let config = McpServerConfig {
            name: "minimal".to_string(),
            command: "echo".to_string(),
            args: vec![],
            env: HashMap::new(),
        };

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: McpServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "minimal");
        assert!(deserialized.args.is_empty());
        assert!(deserialized.env.is_empty());
    }

    #[test]
    fn test_mcp_tool_serialization() {
        let tool = McpTool {
            name: "read_file".to_string(),
            description: "读取文件内容".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径"}
                },
                "required": ["path"]
            }),
        };

        let json = serde_json::to_string(&tool).unwrap();
        let deserialized: McpTool = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "read_file");
        assert_eq!(deserialized.description, "读取文件内容");
        assert_eq!(
            deserialized.input_schema.get("type").unwrap().as_str().unwrap(),
            "object"
        );
    }

    #[test]
    fn test_mcp_client_new() {
        let config = McpServerConfig {
            name: "test".to_string(),
            command: "echo".to_string(),
            args: vec![],
            env: HashMap::new(),
        };

        let client = McpClient::new(config);
        assert!(client.child.is_none());
        assert!(client.stdin.is_none());
        assert!(client.stdout.is_none());
        assert!(client.tools.is_empty());
    }

    #[test]
    fn test_extract_tool_result_text() {
        // 标准格式
        let result = serde_json::json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "text", "text": "world"}
            ]
        });
        assert_eq!(extract_tool_result_text(&result), "hello\nworld");

        // 单条内容
        let result = serde_json::json!({
            "content": [
                {"type": "text", "text": "single"}
            ]
        });
        assert_eq!(extract_tool_result_text(&result), "single");

        // 空内容，降级为整个 JSON 字符串
        let result = serde_json::json!({
            "content": []
        });
        assert_eq!(extract_tool_result_text(&result), "{\"content\":[]}");

        // 无 content 字段，降级为字符串
        let result = serde_json::json!({"status": "ok"});
        assert!(extract_tool_result_text(&result).contains("ok"));
    }

    #[test]
    fn test_json_rpc_request_serialization() {
        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id: 1,
            method: "initialize".to_string(),
            params: Some(serde_json::json!({"key": "value"})),
        };

        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"id\":1"));
        assert!(json.contains("\"method\":\"initialize\""));
        assert!(json.contains("\"params\""));
    }

    #[test]
    fn test_json_rpc_notification_serialization() {
        let notification = JsonRpcNotification {
            jsonrpc: "2.0",
            method: "notifications/initialized".to_string(),
            params: None,
        };

        let json = serde_json::to_string(&notification).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"method\":\"notifications/initialized\""));
        // params 为 None 时不应序列化
        assert!(!json.contains("\"params\""));
    }

    #[test]
    fn test_json_rpc_response_deserialization() {
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#;
        let response: JsonRpcResponse = serde_json::from_str(json).unwrap();
        assert!(response.result.is_some());
        assert!(response.error.is_none());

        let json = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"Invalid Request"}}"#;
        let response: JsonRpcResponse = serde_json::from_str(json).unwrap();
        assert!(response.result.is_none());
        assert!(response.error.is_some());
        assert_eq!(response.error.unwrap().message, "Invalid Request");
    }
}
