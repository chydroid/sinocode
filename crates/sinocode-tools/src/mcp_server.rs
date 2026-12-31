// =============================================================================
// SinoCode Tools - MCP Server 模式
// =============================================================================
// 将 SinoCode 的内置工具通过 MCP 协议暴露给外部 AI Agent 客户端。
//
// 协议版本: 默认 2024-11-05；initialize 按客户端请求回显受支持的版本
// 传输方式: stdio（NDJSON，每行一条 JSON-RPC 消息）
//
// 支持的 MCP 方法:
// - initialize: 握手
// - notifications/initialized: 握手完成通知
// - tools/list: 列出所有可用工具
// - tools/call: 调用指定工具
// - resources/list: 列出资源（当前返回空）
// - prompts/list: 列出提示词（当前返回空）
//
// 主动通知：
// - notifications/tools/list_changed: ToolRegistry 活跃工具表变化时，
//   在最近一次响应之后下发（capabilities.tools.listChanged = true）
// =============================================================================

use crate::executor::ToolExecutor;
use crate::registry::ToolRegistry;
use crate::types::{ShellKind, ToolContext};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tracing::{debug, info, warn};

/// MCP 协议版本
const PROTOCOL_VERSION: &str = "2024-11-05";

/// MCP Server 运行配置
#[derive(Clone)]
pub struct McpServerRunConfig {
    /// 服务器名称
    pub name: String,
    /// 服务器版本
    pub version: String,
    /// 工具执行上下文
    pub tool_context: ToolContext,
}

impl Default for McpServerRunConfig {
    fn default() -> Self {
        Self {
            name: "sinocode".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            tool_context: ToolContext {
                // R12-DEEP-005: current_dir() 失败时 unwrap_or_default() 返回
                // 空 PathBuf，导致 working_dir="" 。空工作目录会导致所有相对路径
                // 解析为当前进程目录，可能引发安全问题。改为回退到 "." 显式表示
                // 当前目录，并记录 warn 便于排查。
                working_dir: std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|e| {
                        tracing::warn!("获取当前目录失败: {}，回退到 \".\" ", e);
                        ".".to_string()
                    }),
                plan_mode: Arc::new(RwLock::new(false)),
                skip_approval: false, // 安全默认：不自动批准，要求用户确认
                permission_mode: Arc::new(RwLock::new("recommended".to_string())),
                auto_approve_low_risk: Arc::new(RwLock::new(true)),
                timeout_ms: 30_000,
                max_file_read_size: 10 * 1024 * 1024,
                command_timeout_secs: 120,
                command_idle_timeout_secs: Arc::new(RwLock::new(28_800)),
                default_shell: Arc::new(RwLock::new(ShellKind::default())),
                os_sandbox_config: None,
                checkpoint_callback: Arc::new(RwLock::new(None)),
                session_history_searcher: None,
                skill_loader: None,
                output_callback: Arc::new(RwLock::new(None)),
                allowed_commands: None,
                allowed_commands_override: Arc::new(RwLock::new(None)),
                session_allowed_commands: Default::default(),
                tool_timeouts: Default::default(),
                permission_rules: Default::default(),
                protected_files: Default::default(),
                runtime_overrides: Default::default(),
                // v1.0.437：MCP server 入口不提供交互式授权，留空
                path_allowlist: Default::default(),
                current_tool_name: Default::default(),
                tool_exec_inflight: Default::default(),
                cancellation_token: tokio_util::sync::CancellationToken::new(),
                stdin_request_tx: None,
                file_fingerprints: Default::default(),
                lsp: Default::default(),
            },
        }
    }
}

// =============================================================================
// JSON-RPC 2.0 消息类型
// =============================================================================

/// JSON-RPC 请求（有 id）
#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    id: Option<serde_json::Value>,
    method: String,
    #[serde(default)]
    params: serde_json::Value,
}

/// JSON-RPC 响应
#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

/// JSON-RPC 错误
#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
}

impl JsonRpcResponse {
    fn success(id: Option<serde_json::Value>, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn error(id: Option<serde_json::Value>, code: i64, message: String) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message,
                data: None,
            }),
        }
    }
}

// =============================================================================
// MCP 工具描述（用于 tools/list 响应）
// =============================================================================

/// MCP 工具定义（暴露给客户端的工具描述）
#[derive(Debug, Serialize)]
struct McpToolDefinition {
    name: String,
    description: String,
    // MCP 协议（tools/list）标准字段名为 inputSchema（驼峰）；客户端
    // `mcp::McpTool` 与 conformance 基线均按此解析。缺少 rename 会发出
    // snake_case 的 input_schema，导致外部客户端读不到工具参数 schema。
    #[serde(rename = "inputSchema")]
    input_schema: serde_json::Value,
}

/// MCP 工具调用结果内容
#[derive(Debug, Serialize)]
struct McpContentItem {
    #[serde(rename = "type")]
    content_type: String,
    text: String,
}

/// MCP 工具调用结果
#[derive(Debug, Serialize)]
struct McpCallResult {
    content: Vec<McpContentItem>,
    #[serde(rename = "isError")]
    is_error: bool,
}

// =============================================================================
// MCP Server 主结构
// =============================================================================

/// MCP Server
///
/// 通过 stdio 与 MCP 客户端通信，将 SinoCode 的工具暴露为 MCP 工具。
pub struct McpServer {
    config: McpServerRunConfig,
    registry: Arc<ToolRegistry>,
    executor: Arc<ToolExecutor>,
    initialized: bool,
    /// 上次已向客户端下发 `tools/list_changed` 时的工具表代次。
    ///
    /// 构造时取**当时**的代次作基线：`ToolRegistry::default()` 会在构造期间
    /// 注册全部内置工具，若从 0 开始，握手后第一条请求就会误报「工具表变了」。
    last_notified_generation: u64,
}

impl McpServer {
    /// 创建 MCP Server
    pub fn new(config: McpServerRunConfig) -> Self {
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(
            registry.clone(),
            config.tool_context.clone(),
        ));
        let generation = registry.tool_list_generation();
        Self {
            config,
            registry,
            executor,
            initialized: false,
            last_notified_generation: generation,
        }
    }

    /// 使用已有的 ToolRegistry 和 ToolExecutor 创建
    pub fn with_executor(
        config: McpServerRunConfig,
        registry: Arc<ToolRegistry>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        let generation = registry.tool_list_generation();
        Self {
            config,
            registry,
            executor,
            initialized: false,
            last_notified_generation: generation,
        }
    }

    /// 运行 MCP Server，从 stdin 读取请求，向 stdout 写入响应
    ///
    /// 异步读取 stdin，不会阻塞 tokio worker 线程。
    pub async fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        info!(
            "MCP Server 启动: {} v{}",
            self.config.name, self.config.version
        );
        let result = self
            .serve(BufReader::new(tokio::io::stdin()), tokio::io::stdout())
            .await;
        info!("MCP Server 退出");
        result
    }

    /// 协议主循环，读写端可注入。
    ///
    /// `run()` 用 stdio，`tests/mcp_server_protocol.rs` 用内存 duplex 驱动
    /// **同一条路径**——不是另写一份协议实现来「自证」。抽出来是为了让
    /// 通知的时序（响应之后、下一次请求之前）能在真实 NDJSON 流上被断言。
    pub async fn serve<R, W>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut line = String::new();

        loop {
            line.clear();
            let bytes_read = reader.read_line(&mut line).await?;
            if bytes_read == 0 {
                // EOF: stdin 已关闭
                break;
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            debug!("收到请求: {}", trimmed);

            // 解析 JSON-RPC 请求
            let request: JsonRpcRequest = match serde_json::from_str(trimmed) {
                Ok(r) => r,
                Err(e) => {
                    let resp = JsonRpcResponse::error(None, -32700, format!("Parse error: {}", e));
                    Self::write_line(&mut writer, &serde_json::to_string(&resp)?).await?;
                    continue;
                }
            };

            // 处理请求
            let response = self.handle_request(&request).await;

            // 通知（无 id）不需要响应
            if request.id.is_some() {
                let resp_json = serde_json::to_string(&response)?;
                debug!("发送响应: {}", resp_json);
                Self::write_line(&mut writer, &resp_json).await?;
            }

            // 响应写完才是安全的通知点：stdio 只有一条输出流，在请求处理
            // 过程中插一行会与在途响应交错，客户端的逐行解析会错位。
            self.emit_tool_list_changed_if_needed(&mut writer).await?;
        }

        Ok(())
    }

    /// 写一条 NDJSON 消息并 flush（stdio 不 flush 客户端会一直等）。
    async fn write_line<W: AsyncWrite + Unpin>(
        writer: &mut W,
        payload: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        writer.write_all(payload.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
        Ok(())
    }

    /// 工具表变了就在响应之后补发 `notifications/tools/list_changed`。
    ///
    /// 三个约束：握手完成前不发（客户端还没声明能力）；代次没变不重复发；
    /// 一次变更只发一条。stdio 是串行单流，服务空闲时的变更要等下一条请求
    /// 才会被观察到，这个限制写在 `docs/mcp-conformance.md` §6，不宣称实时。
    async fn emit_tool_list_changed_if_needed<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.initialized {
            return Ok(());
        }
        let current = self.registry.tool_list_generation();
        if current <= self.last_notified_generation {
            return Ok(());
        }
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed",
            "params": {}
        });
        Self::write_line(writer, &serde_json::to_string(&notification)?).await?;
        self.last_notified_generation = current;
        info!("工具表变更，已下发 notifications/tools/list_changed (代次 {current})");
        Ok(())
    }

    /// 处理单个 JSON-RPC 请求
    async fn handle_request(&mut self, request: &JsonRpcRequest) -> JsonRpcResponse {
        let id = request.id.clone();

        match request.method.as_str() {
            // ── 握手 ──
            "initialize" => self.handle_initialize(id, &request.params),

            // ── 握手完成通知（无响应） ──
            "notifications/initialized" => {
                self.initialized = true;
                info!("MCP 客户端已初始化");
                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: None,
                    result: None,
                    error: None,
                }
            }

            // ── 工具列表 ──
            "tools/list" => self.handle_tools_list(id),

            // ── 工具调用 ──
            "tools/call" => self.handle_tools_call(id, &request.params).await,

            // ── 资源列表（当前不支持） ──
            "resources/list" => JsonRpcResponse::success(id, serde_json::json!({"resources": []})),

            // ── 提示词列表（当前不支持） ──
            "prompts/list" => JsonRpcResponse::success(id, serde_json::json!({"prompts": []})),

            // ── ping ──
            "ping" => JsonRpcResponse::success(id, serde_json::json!({})),

            // ── 未知方法 ──
            method => {
                warn!("未知 MCP 方法: {}", method);
                JsonRpcResponse::error(id, -32601, format!("Method not found: {}", method))
            }
        }
    }

    /// 处理 initialize 请求
    fn handle_initialize(
        &mut self,
        id: Option<serde_json::Value>,
        params: &serde_json::Value,
    ) -> JsonRpcResponse {
        debug!("initialize 参数: {}", params);

        // 按规范回显客户端请求的版本：此前无条件回 2024-11-05 且完全忽略
        // params，会让按新版协议握手的客户端误判协商结果。
        // 只回显本客户端同样支持的版本，未知请求退回自己的默认版本。
        let version = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .and_then(|v| {
                crate::mcp::SUPPORTED_PROTOCOL_VERSIONS
                    .iter()
                    .copied()
                    .find(|supported| *supported == v)
            })
            .unwrap_or(PROTOCOL_VERSION);

        let result = serde_json::json!({
            "protocolVersion": version,
            "capabilities": {
                "tools": {
                    // 动态 ToolRegistry 支持会话中途增减工具；serve() 会在每次
                    // 响应之后比对 tool_list_generation 并下发变更通知。
                    // 客户端据此重新 tools/list，不必重启连接。
                    "listChanged": true
                },
                "resources": {
                    "listChanged": false
                },
                "prompts": {
                    "listChanged": false
                }
            },
            "serverInfo": {
                "name": self.config.name,
                "version": self.config.version
            }
        });

        JsonRpcResponse::success(id, result)
    }

    /// 处理 tools/list 请求
    fn handle_tools_list(&self, id: Option<serde_json::Value>) -> JsonRpcResponse {
        let tools = self.registry.all();

        let mcp_tools: Vec<McpToolDefinition> = tools
            .iter()
            .map(|tool| McpToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                input_schema: tool.parameters.clone(),
            })
            .collect();

        let result = serde_json::json!({
            "tools": mcp_tools
        });

        JsonRpcResponse::success(id, result)
    }

    /// 处理 tools/call 请求
    async fn handle_tools_call(
        &self,
        id: Option<serde_json::Value>,
        params: &serde_json::Value,
    ) -> JsonRpcResponse {
        let tool_name = match params.get("name").and_then(|v| v.as_str()) {
            Some(name) => name.to_string(),
            None => {
                return JsonRpcResponse::error(
                    id,
                    -32602,
                    "Missing 'name' parameter in tools/call".to_string(),
                );
            }
        };

        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        debug!("调用工具: {} 参数: {}", tool_name, arguments);

        // 执行工具
        let result = self.executor.execute(&tool_name, &arguments).await;

        match result {
            Ok(exec_result) => {
                let text = if exec_result.success {
                    exec_result.content.unwrap_or_default()
                } else {
                    exec_result
                        .error
                        .unwrap_or_else(|| "工具执行失败".to_string())
                };

                let mcp_result = McpCallResult {
                    content: vec![McpContentItem {
                        content_type: "text".to_string(),
                        text,
                    }],
                    is_error: !exec_result.success,
                };

                let result_value = serde_json::to_value(&mcp_result).unwrap_or_else(|_| {
                    serde_json::json!({
                        "content": [{"type": "text", "text": "序列化结果失败"}],
                        "isError": true
                    })
                });

                JsonRpcResponse::success(id, result_value)
            }
            Err(e) => {
                let mcp_result = McpCallResult {
                    content: vec![McpContentItem {
                        content_type: "text".to_string(),
                        text: format!("工具执行错误: {}", e),
                    }],
                    is_error: true,
                };

                let result_value = serde_json::to_value(&mcp_result).unwrap_or_else(|_| {
                    serde_json::json!({
                        "content": [{"type": "text", "text": format!("{}", e)}],
                        "isError": true
                    })
                });

                JsonRpcResponse::success(id, result_value)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_server_config_default() {
        let config = McpServerRunConfig::default();
        assert_eq!(config.name, "sinocode");
        assert!(!config.version.is_empty());
        // 安全默认：skip_approval 必须为 false，要求用户确认敏感操作
        assert!(!config.tool_context.skip_approval);
    }

    #[test]
    fn test_json_rpc_response_success() {
        let resp =
            JsonRpcResponse::success(Some(serde_json::json!(1)), serde_json::json!({"ok": true}));
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("\"result\""));
        assert!(!json.contains("\"error\""));
    }

    #[test]
    fn test_json_rpc_response_error() {
        let resp = JsonRpcResponse::error(
            Some(serde_json::json!(2)),
            -32601,
            "Method not found".to_string(),
        );
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("\"error\""));
        assert!(json.contains("-32601"));
        assert!(!json.contains("\"result\""));
    }

    #[test]
    fn test_mcp_tool_definition_serialization() {
        let tool = McpToolDefinition {
            name: "read_file".to_string(),
            description: "读取文件内容".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"}
                },
                "required": ["path"]
            }),
        };
        let json = serde_json::to_string(&tool).unwrap();
        // 12-09 bug：必须输出 MCP 标准字段名 inputSchema，而非 snake_case。
        assert!(json.contains("\"inputSchema\""), "实际序列化: {json}");
        assert!(
            !json.contains("\"input_schema\""),
            "不得输出 snake_case 字段名: {json}"
        );
        assert!(json.contains("\"read_file\""));
    }

    #[test]
    fn test_mcp_call_result_serialization() {
        let result = McpCallResult {
            content: vec![McpContentItem {
                content_type: "text".to_string(),
                text: "hello world".to_string(),
            }],
            is_error: false,
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"content\""));
        assert!(json.contains("\"text\""));
        assert!(json.contains("\"type\":\"text\""));
        assert!(json.contains("\"isError\":false"));
    }

    #[test]
    fn test_mcp_call_result_error_serialization() {
        let result = McpCallResult {
            content: vec![McpContentItem {
                content_type: "text".to_string(),
                text: "执行失败".to_string(),
            }],
            is_error: true,
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"isError\":true"));
    }

    #[tokio::test]
    async fn test_initialize_echoes_supported_client_version() {
        let mut server = McpServer::new(McpServerRunConfig::default());
        for requested in ["2025-06-18", "2025-03-26", "2024-11-05"] {
            let request = JsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "initialize".to_string(),
                params: serde_json::json!({ "protocolVersion": requested }),
            };
            let response = server.handle_request(&request).await;
            assert_eq!(
                response.result.unwrap()["protocolVersion"],
                requested,
                "客户端请求受支持的版本时应回显，而不是钉死 2024-11-05"
            );
        }

        // 未知 / 缺失版本退回服务器自己的默认版本，且不得报错
        for params in [
            serde_json::json!({}),
            serde_json::json!({"protocolVersion": "1999-01-01"}),
        ] {
            let request = JsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "initialize".to_string(),
                params,
            };
            let response = server.handle_request(&request).await;
            assert_eq!(
                response.result.unwrap()["protocolVersion"],
                PROTOCOL_VERSION
            );
        }
    }

    #[tokio::test]
    async fn test_mcp_server_initialize() {
        let mut server = McpServer::new(McpServerRunConfig::default());

        let request = JsonRpcRequest {
            id: Some(serde_json::json!(1)),
            method: "initialize".to_string(),
            params: serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1.0"}
            }),
        };

        let response = server.handle_request(&request).await;

        assert!(response.result.is_some());
        let result = response.result.unwrap();
        assert_eq!(result["protocolVersion"].as_str().unwrap(), "2024-11-05");
        assert!(result["capabilities"]["tools"].is_object());
        assert!(result["serverInfo"]["name"].as_str().unwrap() == "sinocode");
    }

    #[tokio::test]
    async fn test_mcp_server_tools_list() {
        let mut server = McpServer::new(McpServerRunConfig::default());

        let request = JsonRpcRequest {
            id: Some(serde_json::json!(2)),
            method: "tools/list".to_string(),
            params: serde_json::json!({}),
        };

        let response = server.handle_request(&request).await;

        assert!(response.result.is_some());
        let result = response.result.unwrap();
        let tools = result["tools"].as_array().unwrap();
        // 默认注册表应包含内置工具
        assert!(!tools.is_empty());

        // 验证工具结构
        let first_tool = &tools[0];
        assert!(first_tool["name"].is_string());
        assert!(first_tool["description"].is_string());
        // 12-09 bug：tools/list 必须按 MCP 规范返回 inputSchema。
        assert!(
            first_tool["inputSchema"].is_object(),
            "tools/list 应含 inputSchema，实际: {first_tool}"
        );
        assert!(first_tool["input_schema"].is_null());
    }

    #[tokio::test]
    async fn test_mcp_server_unknown_method() {
        let mut server = McpServer::new(McpServerRunConfig::default());

        let request = JsonRpcRequest {
            id: Some(serde_json::json!(3)),
            method: "unknown/method".to_string(),
            params: serde_json::json!({}),
        };

        let response = server.handle_request(&request).await;

        assert!(response.error.is_some());
        let error = response.error.unwrap();
        assert_eq!(error.code, -32601);
    }

    #[tokio::test]
    async fn test_mcp_server_ping() {
        let mut server = McpServer::new(McpServerRunConfig::default());

        let request = JsonRpcRequest {
            id: Some(serde_json::json!(4)),
            method: "ping".to_string(),
            params: serde_json::json!({}),
        };

        let response = server.handle_request(&request).await;

        assert!(response.result.is_some());
    }

    #[tokio::test]
    async fn test_mcp_server_notifications_initialized() {
        let mut server = McpServer::new(McpServerRunConfig::default());
        assert!(!server.initialized);

        let request = JsonRpcRequest {
            id: None,
            method: "notifications/initialized".to_string(),
            params: serde_json::json!({}),
        };

        let _response = server.handle_request(&request).await;
        assert!(server.initialized);
    }

    #[tokio::test]
    async fn test_mcp_server_resources_list() {
        let mut server = McpServer::new(McpServerRunConfig::default());

        let request = JsonRpcRequest {
            id: Some(serde_json::json!(5)),
            method: "resources/list".to_string(),
            params: serde_json::json!({}),
        };

        let response = server.handle_request(&request).await;
        assert!(response.result.is_some());
        let result = response.result.unwrap();
        assert!(result["resources"].is_array());
        assert_eq!(result["resources"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_initialize_declares_tool_list_changed() {
        let mut server = McpServer::new(McpServerRunConfig::default());
        let request = JsonRpcRequest {
            id: Some(serde_json::json!(1)),
            method: "initialize".to_string(),
            params: serde_json::json!({ "protocolVersion": "2025-06-18" }),
        };
        let result = server.handle_request(&request).await.result.unwrap();
        assert_eq!(
            result["capabilities"]["tools"]["listChanged"], true,
            "动态 registry 已能下发变更通知，必须声明该能力"
        );
        // 没有下发通道的能力仍为 false，不得一起虚报
        assert_eq!(result["capabilities"]["resources"]["listChanged"], false);
        assert_eq!(result["capabilities"]["prompts"]["listChanged"], false);
    }

    #[test]
    fn test_server_baselines_generation_at_construction() {
        // ToolRegistry::default() 会在构造期间注册全部内置工具；若基线从 0
        // 起算，握手后第一条请求就会误报「工具表变了」。
        let server = McpServer::new(McpServerRunConfig::default());
        assert_eq!(
            server.last_notified_generation,
            server.registry.tool_list_generation()
        );
        assert!(!server.initialized, "握手完成前不得下发通知");
    }
}
