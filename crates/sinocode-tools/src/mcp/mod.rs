// =============================================================================
// SinoCode Tools - MCP 客户端（stdio + HTTP+SSE 传输）
// =============================================================================
// 实现 MCP (Model Context Protocol) 客户端，支持两种传输方式：
// 1. stdio 传输：通过子进程 stdin/stdout 与 MCP 服务器通信
// 2. HTTP+SSE 传输：通过 HTTP POST 发送请求，SSE 接收响应
//
// MCP 使用 JSON-RPC 2.0 协议。
//
// 启动流程：
// 1. 建立连接（spawn 子进程 或 HTTP 连接）
// 2. 发送 initialize 请求
// 3. 发送 initialized 通知
// 4. 调用 tools/list 获取可用工具
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::process_tree::ProcessTreeChild;
use crate::types::ToolExecutionResult;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

pub mod stdio_reader;

// =============================================================================
// 工具表变更代次（notifications/tools/list_changed）
// =============================================================================

/// MCP 服务器通知「工具表变了」的代次计数器。
///
/// MCP 规范允许服务端在声明 `capabilities.tools.listChanged=true` 后主动推送
/// `notifications/tools/list_changed`。此前 stdio 侧该通知落进通知 match 的
/// `_ => {}`、HTTP SSE 侧只解析 `result` / `error`，两条路径都把通知吞掉；
/// 上层要等用户手动刷新或进程重启才会重新 `tools/list`。
///
/// 本类型由 stdio / HTTP 两侧共用：读到通知时递增，上层（AgentLoop）在轮次
/// 边界比对 [`ToolListGeneration::get`]，变化即触发 `refresh_mcp_tools()`。
#[derive(Debug, Default, Clone)]
pub struct ToolListGeneration(Arc<AtomicU64>);

impl ToolListGeneration {
    /// 当前代次（0 = 自连接以来没收到过变更通知）
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// 观察一条 JSON-RPC 通知；是工具表变更通知则递增并返回 `true`。
    ///
    /// 抽成共享方法是为了让「stdio 通知 match」与「HTTP SSE 事件解析」两条
    /// 路径不可能对同一通知产生不同判定，也让该行为可被单测直接覆盖。
    pub fn observe_notification(&self, method: &str) -> bool {
        if method != "notifications/tools/list_changed" {
            return false;
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        true
    }
}

// =============================================================================
// 协议版本协商
// =============================================================================

/// 客户端在 `initialize` 中请求的版本。
///
/// MCP 规范要求客户端只发它希望使用的**单个**版本；服务端若不支持，
/// 应回自己支持的版本，客户端再用 [`SUPPORTED_PROTOCOL_VERSIONS`] 校验。
/// 选 `2025-06-18`：主流 SDK 已实现，且不需要 2025-11-25 才引入的
/// elicitation / tasks 能力（本项目未实现，贸然声明等于能力虚报）。
///
/// 历史：此前硬编码 `2024-11-05`，且把 initialize 响应赋给 `_init_result`
/// 直接丢弃 —— 既不知道服务端实际用了哪个版本，也无法发送
/// `MCP-Protocol-Version` 请求头，连接只接受新版本的服务端时行为不可预期。
pub const CLIENT_PROTOCOL_VERSION: &str = "2025-06-18";

/// 本客户端可接受的服务端版本（按优先级降序）
///
/// 保留 `2024-11-05` 是为了兼容大量只实现历史版本的服务端。
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// 把服务端在 initialize 响应里返回的版本归一到本客户端支持的版本。
///
/// 返回 `None` 表示「服务端没回或回了不认识的版本」：调用方按最保守的
/// 兼容模式继续（记 warn、不发送版本头、不断连）。老实现常不严格回
/// `protocolVersion`，为可用性宁可少发一个头，也不能让整个服务器不可用。
pub fn accept_server_protocol_version(result: &serde_json::Value) -> Option<&'static str> {
    let returned = result.get("protocolVersion").and_then(|v| v.as_str())?;
    SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|supported| *supported == returned)
}

/// 构造客户端 `initialize` 参数（stdio 与 HTTP 共用）。
///
/// 能力声明必须与真实实现一致：当前只实现了 `notifications/message`（logging），
/// 未实现 `sampling` / `roots` 反向请求，因此不声明这两项。虚报会让服务端
/// 发起反向请求后一直等待超时（评估见 docs/mcp-sampling-roots-assessment.md）。
fn client_initialize_params() -> serde_json::Value {
    serde_json::json!({
        "protocolVersion": CLIENT_PROTOCOL_VERSION,
        "capabilities": {
            "logging": {}
        },
        "clientInfo": {
            "name": "sinocode",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

// =============================================================================
// MCP 传输配置
// =============================================================================

/// MCP 传输配置
///
/// 支持 stdio 和 HTTP 两种传输方式。
/// stdio 传输通过子进程与 MCP 服务器通信，
/// HTTP 传输通过 HTTP POST 请求与远程 MCP 服务器通信。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum McpTransportConfig {
    /// stdio 传输：启动子进程，通过 stdin/stdout 通信
    #[serde(rename = "stdio")]
    Stdio {
        /// 启动命令
        command: String,
        /// 命令参数
        #[serde(default)]
        args: Vec<String>,
        /// 环境变量
        #[serde(default)]
        env: HashMap<String, String>,
    },
    /// HTTP 传输：通过 HTTP POST 请求与远程 MCP 服务器通信
    #[serde(rename = "http")]
    Http {
        /// 服务器 URL
        url: String,
        /// 自定义请求头
        #[serde(default)]
        headers: HashMap<String, String>,
    },
}

// =============================================================================
// MCP 服务器配置（向后兼容）
// =============================================================================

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
    /// 启动时是否自动连接。
    ///
    /// false = 停用：不拉起子进程、工具不注册进 ToolRegistry（不进入模型提示词），
    /// 需要时在设置面板临时启用；true（默认，旧配置缺省即此值）= 启动自动连接。
    #[serde(default = "default_auto_connect")]
    pub auto_connect: bool,
}

/// 旧版 mcp_servers.json 没有 auto_connect 字段，缺省视为自动连接（向后兼容）。
fn default_auto_connect() -> bool {
    true
}

impl McpServerConfig {
    /// 转换为 stdio 传输配置
    pub fn to_transport_config(&self) -> McpTransportConfig {
        McpTransportConfig::Stdio {
            command: self.command.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
        }
    }
}

// =============================================================================
// MCP 数据类型
// =============================================================================

/// MCP 工具定义（从 MCP 服务器获取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    /// 工具名称
    pub name: String,
    /// 工具描述
    #[serde(default)]
    pub description: String,
    /// 输入参数 Schema（JSON Schema 格式），MCP 协议标准字段名为 inputSchema（驼峰）
    #[serde(rename = "inputSchema")]
    pub input_schema: serde_json::Value,
}

/// MCP 资源信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceInfo {
    pub uri: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, alias = "mimeType")]
    pub mime_type: Option<String>,
}

/// `resources/list` 的一页结果（含分页游标）
///
/// DSH `list_mcp_resources` 原样透传 cursor 并回显 nextCursor；此前
/// SinoCode 每次都发 `{}` 且丢弃 nextCursor，分页服务器只能看到第一页。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourcePage {
    pub items: Vec<ResourceInfo>,
    #[serde(rename = "nextCursor")]
    pub next_cursor: Option<String>,
}

/// `resources/templates/list` 返回的资源 URI 模板
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceTemplateInfo {
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "mimeType")]
    pub mime_type: Option<String>,
}

/// `resources/templates/list` 的一页结果（含分页游标）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceTemplatePage {
    pub items: Vec<ResourceTemplateInfo>,
    #[serde(rename = "nextCursor")]
    pub next_cursor: Option<String>,
}

/// 解析 `resources/list` 响应为一页（items + nextCursor）
fn parse_resource_page(result: &serde_json::Value) -> ToolResult<ResourcePage> {
    let resources = result
        .get("resources")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(vec![]));
    let items: Vec<ResourceInfo> = serde_json::from_value(resources)
        .map_err(|e| ToolError::Internal(format!("解析资源列表失败: {}", e)))?;
    Ok(ResourcePage {
        items,
        next_cursor: next_cursor(result),
    })
}

/// 解析 `resources/templates/list` 响应为一页（items + nextCursor）
fn parse_resource_template_page(result: &serde_json::Value) -> ToolResult<ResourceTemplatePage> {
    let templates = result
        .get("resourceTemplates")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(vec![]));
    let items: Vec<ResourceTemplateInfo> = serde_json::from_value(templates)
        .map_err(|e| ToolError::Internal(format!("解析资源模板列表失败: {}", e)))?;
    Ok(ResourceTemplatePage {
        items,
        next_cursor: next_cursor(result),
    })
}

/// 从列表中取 `nextCursor`（空串视为无下一页）
fn next_cursor(result: &serde_json::Value) -> Option<String> {
    result
        .get("nextCursor")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 组装资源列表分页请求参数
fn cursor_params(cursor: Option<&str>) -> serde_json::Value {
    match cursor {
        Some(c) if !c.trim().is_empty() => serde_json::json!({ "cursor": c }),
        _ => serde_json::json!({}),
    }
}

/// MCP 资源内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceContent {
    pub uri: String,
    #[serde(default, alias = "mimeType")]
    pub mime_type: Option<String>,
    pub text: Option<String>,
    pub blob: Option<String>, // base64 编码
}

/// MCP 提示词信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Option<Vec<PromptArgument>>,
}

/// MCP 提示词参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArgument {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: Option<bool>,
}

/// MCP 提示词结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptResult {
    #[serde(default)]
    pub description: Option<String>,
    pub messages: Vec<PromptMessage>,
}

/// MCP 提示词消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    pub role: String,
    pub content: PromptMessageContent,
}

/// MCP 提示词消息内容
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PromptMessageContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image {
        data: String,
        #[serde(alias = "mimeType")]
        mime_type: String,
    },
    #[serde(rename = "resource")]
    Resource { resource: ResourceContent },
}

// =============================================================================
// JSON-RPC 内部类型
// =============================================================================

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
///
/// `id` 不能固定为 `u64`：JSON-RPC 2.0 规范允许 id 为字符串，而部分 MCP
/// 服务器（如某些 Python 实现）确实用字符串 id。旧实现用 `Option<u64>` 反序列化，
/// 遇到字符串 id 时静默变成 None，导致本请求的响应被当成「别人的」永久丢弃，
/// 请求只能空耗到 300s 超时。这里保留原始 Value，匹配时再做数字/字符串双重判定。
#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    id: Option<serde_json::Value>,
    result: Option<serde_json::Value>,
    error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 错误
#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    data: Option<serde_json::Value>,
}

/// 判断 JSON-RPC 响应里的 id（原始 Value）是否等于请求 id（u64）。
///
/// JSON-RPC 2.0 规范允许 id 为 number 或 string，二者语义等价但序列化形态不同。
/// 只做 `as_u64` 比较会让字符串 id 的响应永远对不上号。
fn jsonrpc_id_matches(resp_id: &serde_json::Value, expected: u64) -> bool {
    jsonrpc_id_u64(resp_id) == Some(expected)
}

/// JSON-RPC 2.0 允许 id 为 number 或数字字符串，二者都映射到同一个 u64 键。
fn jsonrpc_id_u64(value: &serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.parse::<u64>().ok(),
        _ => None,
    }
}

/// 从 SSE 字节缓冲区里切出一个完整事件。
///
/// 返回 `(事件字节, 已消费字节数)`；没有完整事件时返回 `None`。事件边界是
/// 一个空行，允许 `\r\n\r\n`、`\r\r`、`\n\n` 以及它们的混合。字节层判定
/// 保证跨 chunk 的 UTF-8 字符不会被 `from_utf8_lossy` 拆坏。
fn take_sse_event(buffer: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut i = 0;
    while i < buffer.len() {
        if buffer[i] != b'\r' && buffer[i] != b'\n' {
            i += 1;
            continue;
        }
        // 连续的行尾序列里数「行尾个数」：`\r\n` 算一个，孤立的 `\r` 或 `\n`
        // 各算一个。出现第 2 个行尾即说明中间夹了一个空行 = 事件结束。
        let start = i;
        let mut line_ends = 0usize;
        while i < buffer.len() {
            match buffer[i] {
                b'\r' => {
                    line_ends += 1;
                    i += 1;
                    if i < buffer.len() && buffer[i] == b'\n' {
                        i += 1;
                    }
                }
                b'\n' => {
                    line_ends += 1;
                    i += 1;
                }
                _ => break,
            }
            if line_ends >= 2 {
                return Some((buffer[..start].to_vec(), i));
            }
        }
    }
    None
}

/// 事件内行切分：SSE 规范允许 `\r\n` / `\r` / `\n` 三种行边界，统一切分并
/// 丢弃空行（`\r\n` 切出的空串）。事件**之间**的边界由 `take_sse_event` 处理。
fn sse_event_lines(event_text: &str) -> impl Iterator<Item = &str> {
    event_text.split(['\n', '\r']).filter(|s| !s.is_empty())
}

// =============================================================================
// MCP 进度通知
// =============================================================================

/// MCP 进度通知
///
/// 当服务器发送 `notifications/progress` 时，通过通道转发给前端。
#[derive(Debug, Clone, Serialize)]
pub struct ProgressNotification {
    /// 服务器名称
    pub server_name: String,
    /// 工具名称（可能为空，需要从 progressToken 关联）
    pub tool_name: String,
    /// 当前进度值
    pub progress: f64,
    /// 总量（可选）
    pub total: Option<f64>,
    /// 进度消息（可选）
    pub message: Option<String>,
}

// =============================================================================
// Stdio MCP 客户端
// =============================================================================

/// stdio 传输的 MCP 客户端
///
/// 通过子进程的 stdin/stdout 与 MCP 服务器通信。
struct StdioMcpClient {
    /// 服务器配置
    config: McpServerConfig,
    /// 子进程（纳入进程树隔离，确保超时/停止时回收整棵树）
    child: Option<ProcessTreeChild>,
    /// 子进程的 stdin 写入端
    stdin: Option<Arc<Mutex<tokio::process::ChildStdin>>>,
    /// 子进程的 stderr 输出缓冲区（后台任务持续读取，防止管道缓冲区满阻塞进程）
    stderr_output: Option<Arc<Mutex<String>>>,
    /// stdio 常驻读取任务（独占 stdout，按 id 分发响应、实时处理空闲期通知）
    reader_handle: Option<tokio::task::JoinHandle<stdio_reader::ReaderExit>>,
    /// 请求/响应分发器：请求侧注册 oneshot，reader 按 JSON-RPC id 投递
    router: stdio_reader::ResponseRouter,
    /// 可用工具列表
    tools: Vec<McpTool>,
    /// JSON-RPC 请求 ID 计数器
    next_id: Arc<AtomicU64>,
    /// 正在等待响应的请求的取消令牌
    pending_requests: Arc<RwLock<HashMap<u64, CancellationToken>>>,
    /// 进度通知发送端（可选，用于转发 notifications/progress 到前端）
    progress_tx: Option<mpsc::UnboundedSender<ProgressNotification>>,
    /// 工具表变更通知代次（上层据此决定是否重新拉 tools/list）
    tool_list_generation: ToolListGeneration,
}

/// 处理 stdio 服务器推送的 JSON-RPC 通知与反向请求。
///
/// 由常驻 reader 调用（不再嵌在「等待某个请求响应」的读循环里），因此服务器
/// 在**完全没有在途请求**时推送的通知也会被实时处理。只做观测与转发：
/// 工具表变更只推进代次，不在此处重入 `tools/list`（会与在途请求争抢 stdin），
/// 刷新仍由上层在轮次边界统一做。
///
/// M1：带 `id` 且有 `method` 的是服务器→客户端**请求**（如 `ping`），不是通知，
/// 必须回一个响应，否则服务器永远等不到。经既有 stdin 写通道回空 result
/// （stdout 仍由 reader 独占，不破坏单流契约）。
async fn handle_stdio_notification<W: tokio::io::AsyncWrite + Unpin>(
    response: &serde_json::Value,
    pending_requests: &Arc<RwLock<HashMap<u64, CancellationToken>>>,
    generation: &ToolListGeneration,
    progress_tx: Option<&mpsc::UnboundedSender<ProgressNotification>>,
    server_name: &str,
    reply_stdin: Option<&Arc<tokio::sync::Mutex<W>>>,
) {
    // M1：反向请求（有 id 且有 method）就地回空 result，不当通知吞掉。
    if let (Some(id), Some(method)) = (
        response.get("id"),
        response.get("method").and_then(|m| m.as_str()),
    ) {
        if let Some(stdin) = reply_stdin {
            write_stdio_reverse_response(stdin, id, method, server_name).await;
        } else {
            tracing::warn!(
                "MCP 服务器 [{}] 反向请求 {} 无 stdin 写通道，无法应答",
                server_name,
                method
            );
        }
        return;
    }
    let Some(notif_method) = response.get("method").and_then(|m| m.as_str()) else {
        return;
    };
    let notif_params = response
        .get("params")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    match notif_method {
        // 服务器取消通知
        "notifications/cancelled" => {
            if let Some(request_id) = notif_params.get("requestId").and_then(jsonrpc_id_u64) {
                if let Some(token) = pending_requests.read().await.get(&request_id) {
                    token.cancel();
                    tracing::debug!("收到服务器取消通知: request_id={}", request_id);
                }
            }
        }
        // 进度通知
        "notifications/progress" => {
            let progress = notif_params
                .get("progress")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let total = notif_params.get("total").and_then(|v| v.as_f64());
            let message = notif_params
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            tracing::debug!(
                "MCP 进度通知 [{}]: {}/{}",
                server_name,
                progress,
                total.unwrap_or(0.0)
            );
            if let Some(tx) = progress_tx {
                // R14-DEEP-017: broadcast send 失败（所有接收端关闭）
                // 不影响工具执行，但记录 debug 日志便于诊断订阅者生命周期
                if let Err(e) = tx.send(ProgressNotification {
                    server_name: server_name.to_string(),
                    tool_name: String::new(),
                    progress,
                    total,
                    message,
                }) {
                    tracing::debug!(
                        "MCP 进度通知广播失败（无活跃订阅者）[{}]: {}",
                        server_name,
                        e
                    );
                }
            }
        }
        // 日志通知
        "notifications/message" => {
            let level = notif_params
                .get("level")
                .and_then(|v| v.as_str())
                .unwrap_or("info");
            let data = notif_params
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            match level {
                "debug" => tracing::debug!("MCP 日志 [{}]: {}", server_name, data),
                "info" => tracing::info!("MCP 日志 [{}]: {}", server_name, data),
                "warning" => tracing::warn!("MCP 日志 [{}]: {}", server_name, data),
                "error" => tracing::error!("MCP 日志 [{}]: {}", server_name, data),
                _ => tracing::info!("MCP 日志 [{}]: {}", server_name, data),
            }
        }
        // 工具表变更：只记代次，刷新交给轮次边界
        "notifications/tools/list_changed" => {
            generation.observe_notification(notif_method);
            tracing::info!(
                "MCP 服务器 [{}] 工具表已变更，代次 -> {}",
                server_name,
                generation.get()
            );
        }
        _ => {}
    }
    tracing::debug!("跳过 MCP 通知: {:?}", response);
}

/// M1：向服务器回写反向请求的空 result 响应（id 原样回显）。
///
/// 走既有 stdin 写通道（与请求侧同一把锁），不触碰 reader 独占的 stdout。
/// 写失败只记日志：反向请求多为 ping/采样，不应影响主请求流。
async fn write_stdio_reverse_response<W: tokio::io::AsyncWrite + Unpin>(
    stdin: &Arc<tokio::sync::Mutex<W>>,
    id: &serde_json::Value,
    method: &str,
    server_name: &str,
) {
    let resp = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {}
    });
    let line = format!("{}\n", resp);
    let mut guard = stdin.lock().await;
    use tokio::io::AsyncWriteExt;
    if let Err(e) = guard.write_all(line.as_bytes()).await {
        tracing::warn!(
            "MCP 服务器 [{}] 反向请求 {} 应答写入失败: {}",
            server_name,
            method,
            e
        );
    } else if let Err(e) = guard.flush().await {
        tracing::warn!(
            "MCP 服务器 [{}] 反向请求 {} 应答 flush 失败: {}",
            server_name,
            method,
            e
        );
    } else {
        tracing::debug!(
            "MCP 服务器 [{}] 反向请求 {} 已回空 result",
            server_name,
            method
        );
    }
}

/// stdout EOF 时构造诊断文本（保留 stderr 尾部，与旧读循环口径一致）。
///
/// 由 reader 在 EOF 时同步调用：用 `try_lock` 读 stderr 缓冲，拿不到锁也不
/// 阻塞读取任务（此时进程已关闭 stdout，锁只可能被 stderr 任务短暂持有）。
fn build_stdio_eof_reason(stderr_output: &Arc<Mutex<String>>) -> String {
    let mut reason = "MCP 服务器关闭了 stdout".to_string();
    if let Ok(buf) = stderr_output.try_lock() {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            // 统一按 char 计数：`take(2000)` 截的是字符数，若省略量按字节算，
            // 多字节 stderr（中文）会输出「省略 N 字符」但实际一个都没省略。
            let total_chars = trimmed.chars().count();
            let skipped = total_chars.saturating_sub(2000);
            let tail: String = trimmed.chars().skip(skipped).collect();
            let excerpt = if skipped > 0 {
                format!("...（省略 {} 字符）", skipped)
            } else {
                String::new()
            };
            reason.push_str(&format!("\nstderr 输出:\n{}{}", excerpt, tail));
        }
    }
    reason
}

/// 校验 MCP stdio 启动命令与参数，防止恶意配置启动任意进程。
fn validate_mcp_stdio_command(command: &str, args: &[String]) -> ToolResult<()> {
    if command.is_empty() {
        return Err(ToolError::Internal("MCP 启动命令不能为空".to_string()));
    }
    if command.starts_with('-') {
        return Err(ToolError::Internal(format!(
            "MCP 启动命令不能以 '-' 开头: {}",
            command
        )));
    }
    // 阻止路径遍历：按路径分量判定（Windows `..` 段 / Unix `../` 前缀），
    // 而非子串匹配 `..`（误杀 `./mcp-server`、`C:\tools\..\x` 等合法路径）。
    let path = std::path::PathBuf::from(command);
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ToolError::Internal(format!(
            "MCP 启动命令包含路径遍历: {}",
            command
        )));
    }
    // 阻止空参数与参数内路径遍历
    for arg in args {
        if arg.is_empty() {
            return Err(ToolError::Internal("MCP 启动参数不能为空".to_string()));
        }
        let arg_path = std::path::PathBuf::from(arg);
        if arg_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(ToolError::Internal(format!(
                "MCP 启动参数包含路径遍历: {}",
                arg
            )));
        }
    }
    Ok(())
}

impl StdioMcpClient {
    /// 创建新的 stdio MCP 客户端
    fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            child: None,
            stdin: None,
            stderr_output: None,
            reader_handle: None,
            router: stdio_reader::ResponseRouter::new(),
            tools: Vec::new(),
            next_id: Arc::new(AtomicU64::new(1)),
            pending_requests: Arc::new(RwLock::new(HashMap::new())),
            progress_tx: None,
            tool_list_generation: ToolListGeneration::default(),
        }
    }

    /// 设置进度通知发送端
    ///
    /// 设置后，服务器发送的 `notifications/progress` 将通过此通道转发给前端。
    pub fn set_progress_sender(&mut self, tx: mpsc::UnboundedSender<ProgressNotification>) {
        self.progress_tx = Some(tx);
    }

    /// 停止常驻 reader（stop / Drop / 重启共用）。
    ///
    /// 进程树终止后 stdout 会 EOF，reader 通常自行退出；显式 abort 是为了让
    /// 句柄立即释放，不依赖子进程是否配合关闭管道。
    fn abort_reader(&mut self) {
        if let Some(handle) = self.reader_handle.take() {
            handle.abort();
        }
    }

    /// 检查子进程是否仍在运行
    ///
    /// 用于健康检查：child 为 None 说明未启动或已停止；
    /// child 为 Some 但 try_wait 返回 Ok(Some(_)) 说明进程已退出。
    pub fn is_process_alive(&mut self) -> bool {
        match &mut self.child {
            None => false,
            Some(child) => {
                // try_wait 返回 Ok(None) 表示进程仍在运行
                match child.try_wait() {
                    Ok(None) => true,
                    Ok(Some(_)) => false, // 进程已退出
                    Err(_) => false,      // 无法获取状态，视为不可用
                }
            }
        }
    }

    /// 启动 MCP 服务器并初始化
    async fn start(&mut self) -> ToolResult<()> {
        if self.child.is_some() {
            return Err(ToolError::Internal("MCP 服务器已在运行".to_string()));
        }

        // 校验启动命令与参数，防止恶意配置启动任意进程
        validate_mcp_stdio_command(&self.config.command, &self.config.args)?;

        // 1. spawn 子进程（纳入进程树隔离，超时/停止时终止整棵进程树）
        let mut cmd = Command::new(crate::process_tree::resolve_program(&self.config.command));
        cmd.args(&self.config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // v1.0.457：Windows 下 CREATE_NO_WINDOW。
        // MCP 服务器（如 npx/node 包装的 stdio server）多为控制台子系统程序，
        // GUI（无自有控制台）spawn 它们时会闪现控制台窗口——会话启动/装载数个
        // MCP server 时会连续闪窗。与 hooks.rs / checkpoint.rs 既有做法一致。
        #[cfg(target_os = "windows")]
        {
            // tokio::process::Command 自带 creation_flags（Windows），无需 CommandExt
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // 设置环境变量，过滤动态链接器相关等危险变量
        for (key, value) in &self.config.env {
            if key.starts_with("LD_") || key.starts_with("DYLD_") {
                tracing::warn!(
                    "跳过危险的环境变量 '{}'（MCP 服务器 '{}'）",
                    key,
                    self.config.name
                );
                continue;
            }
            cmd.env(key, value);
        }

        let mut process_tree_child = crate::process_tree::spawn_with_process_tree(&mut cmd)
            .map_err(|e| {
                ToolError::Internal(format!(
                    "启动 MCP 服务器 '{}' 失败: {}",
                    self.config.name, e
                ))
            })?;

        // 获取 stdin/stdout/stderr 句柄
        let stdin = process_tree_child
            .stdin()
            .ok_or_else(|| ToolError::Internal("无法获取 MCP 服务器 stdin".to_string()))?;
        let stdout = process_tree_child
            .stdout()
            .ok_or_else(|| ToolError::Internal("无法获取 MCP 服务器 stdout".to_string()))?;
        let stderr = process_tree_child
            .stderr()
            .ok_or_else(|| ToolError::Internal("无法获取 MCP 服务器 stderr".to_string()))?;

        // 后台任务：持续读取 stderr 到缓冲区，防止管道缓冲区满阻塞子进程
        let stderr_output = Arc::new(Mutex::new(String::new()));
        let stderr_output_clone = stderr_output.clone();
        let server_name = self.config.name.clone();
        tokio::spawn(async move {
            let mut stderr_reader = tokio::io::BufReader::new(stderr);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                // 使用 read_until 读取到换行符
                match tokio::io::AsyncBufReadExt::read_until(&mut stderr_reader, b'\n', &mut buf)
                    .await
                {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        // 非 UTF-8 stderr（GBK 编码的中文日志、服务器输出的乱码字节）
                        // 此前走 `String::from_utf8(..)` 的 Err 分支，整块被丢弃、
                        // 诊断缓冲里什么都留不下。改用 lossy 解码：非法字节变成
                        // U+FFFD，但可读部分完整保留。
                        let s = String::from_utf8_lossy(&buf);
                        let mut output = stderr_output_clone.lock().await;
                        output.push_str(&s);
                        // 限制缓冲区大小，防止内存泄漏
                        if output.len() > 1024 * 1024 {
                            // 保留最后 1MB；drain 边界必须落在字符边界上，
                            // 否则中文/emoji 日志被 1MB 阈值从中间切断会 panic，
                            // stderr 读取任务随后终止、诊断输出全部丢失。
                            let mut drain = output.len() - 1024 * 1024;
                            while drain < output.len() && !output.is_char_boundary(drain) {
                                drain += 1;
                            }
                            output.drain(..drain);
                        }
                        drop(output);
                        tracing::trace!(
                            "[MCP {}] stderr: {}",
                            server_name,
                            String::from_utf8_lossy(&buf).trim()
                        );
                    }
                    Err(_) => break,
                }
            }
        });

        self.child = Some(process_tree_child);
        self.stdin = Some(Arc::new(Mutex::new(stdin)));
        self.stderr_output = Some(stderr_output.clone());

        // 常驻 reader 独占 stdout：空闲期推送也能被实时读到，响应按 JSON-RPC id
        // 分发给各自的 oneshot。请求侧不再持有 stdout 锁，也就不再需要
        // 「代读响应暂存表」。
        // 重启（stop → start）时必须换掉旧 router：旧 reader 若在进程退出时
        // 已把它标记为 closed，新连接的请求会立即拿到「stdout 已关闭」。
        self.abort_reader();
        self.router = stdio_reader::ResponseRouter::new();
        let router = self.router.clone();
        let pending_requests = self.pending_requests.clone();
        let generation = self.tool_list_generation.clone();
        let progress_tx = self.progress_tx.clone();
        let server_name = self.config.name.clone();
        let stderr_for_eof = stderr_output.clone();
        // M1：反向请求应答走既有 stdin 写通道（stdout 仍由 reader 独占）
        let stdin_reply = self.stdin.clone();
        self.reader_handle = Some(stdio_reader::spawn_stdio_reader(
            BufReader::new(stdout),
            router,
            move |value| {
                let pending = pending_requests.clone();
                let gen = generation.clone();
                let tx = progress_tx.clone();
                let name = server_name.clone();
                let reply = stdin_reply.clone();
                async move {
                    handle_stdio_notification(
                        &value,
                        &pending,
                        &gen,
                        tx.as_ref(),
                        &name,
                        reply.as_ref(),
                    )
                    .await;
                }
            },
            move || build_stdio_eof_reason(&stderr_for_eof),
        ));

        tracing::info!("MCP 服务器 '{}' 已启动 (stdio)", self.config.name);

        // 2. 发送 initialize 请求
        let init_params = client_initialize_params();

        let init_result = self.send_request("initialize", init_params).await?;
        // 不再丢弃握手响应：服务端可能降级到老版本，记录下来便于诊断。
        match accept_server_protocol_version(&init_result) {
            Some(v) => tracing::debug!("MCP 服务器 '{}' 协议版本协商结果: {}", self.config.name, v),
            None => tracing::warn!(
                "MCP 服务器 '{}' 未返回可识别的 protocolVersion，按兼容模式继续",
                self.config.name
            ),
        }
        tracing::debug!("MCP initialize 响应已收到");

        // 3. 发送 initialized 通知
        self.send_notification("notifications/initialized", None)
            .await?;
        tracing::debug!("已发送 initialized 通知");

        // 4. 获取工具列表
        self.tools = self.fetch_tool_list().await?;
        tracing::info!(
            "MCP 服务器 '{}' 提供 {} 个工具",
            self.config.name,
            self.tools.len()
        );

        Ok(())
    }

    /// 停止 MCP 服务器
    async fn stop(&mut self) -> ToolResult<()> {
        if let Some(mut child) = self.child.take() {
            // 终止整棵进程树（包括孙子进程），避免仅杀掉直接子进程留下孤儿
            child.terminate_tree();
            // 最多等待 3 秒让进程退出，避免无限阻塞
            let wait_result =
                tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;
            // Bug High 修复：3 秒超时后进程仍未退出会变成僵尸进程。
            // 显式再次 terminate_tree 并 wait，确保子进程被回收。
            if wait_result.is_err() {
                tracing::warn!(
                    "MCP 服务器 '{}' 3 秒内未退出，强制 terminate",
                    self.config.name
                );
                // child.wait() 的 future 已被 timeout 丢弃，但 child 本身仍有效
                // 再次 terminate_tree（幂等，内部调用 start_kill）并同步等待
                child.terminate_tree();
                // 最终等待（再给 1 秒）
                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), child.wait()).await;
            }
            tracing::info!("MCP 服务器 '{}' 已停止", self.config.name);
        }
        self.stdin = None;
        self.abort_reader();
        self.tools.clear();
        // 超时/取消路径会在外层 select 完成前丢弃调用 future：这里兜底清空
        // 请求注册表并关闭 router，避免 pending_requests 与在途 oneshot 泄漏。
        self.pending_requests.write().await.clear();
        self.router
            .mark_closed("MCP 服务器已停止".to_string())
            .await;
        Ok(())
    }

    /// 列出可用工具
    async fn list_tools(&mut self) -> ToolResult<Vec<McpTool>> {
        self.tools = self.fetch_tool_list().await?;
        Ok(self.tools.clone())
    }

    /// 调用工具
    async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        // M6 加固：委托给 call_tool_with_cancel，无外部取消令牌
        self.call_tool_with_cancel(name, arguments, None).await
    }

    /// 调用工具（支持外部 CancellationToken）
    ///
    /// M6 加固：在原 call_tool 基础上增加外部取消令牌监听。
    /// - `external_cancel = None`：行为与原 call_tool 完全一致
    /// - `external_cancel = Some(token)`：select! 同时监听 internal token（cancel_request 触发）
    ///   和 external token（ToolContext.cancellation_token 触发）
    ///   任一触发都返回 Err(ToolError::Cancelled)，并在 external 触发时发送
    ///   `notifications/cancelled` 通知让 server 端及时终止长任务
    pub async fn call_tool_with_cancel(
        &self,
        name: &str,
        arguments: serde_json::Value,
        external_cancel: Option<&CancellationToken>,
    ) -> ToolResult<ToolExecutionResult> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        self.pending_requests
            .write()
            .await
            .insert(id, token.clone());

        let params = serde_json::json!({
            "name": name,
            "arguments": arguments
        });

        let result = match external_cancel {
            Some(ext) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => Err(ToolError::Cancelled),
                    _ = ext.cancelled() => {
                        // M6: 外部取消时，发送 MCP notifications/cancelled 通知
                        // cancel_request 内部会 token.cancel() + send_notification
                        // R14-DEEP-016: 不再静默丢弃取消通知发送错误。
                        // 发送失败通常意味着 MCP 服务器 stdin 管道已关闭或无响应，
                        // 此时服务器可能仍在后台运行工具，记录 warn 日志便于诊断。
                        if let Err(e) = self.cancel_request(id).await {
                            tracing::warn!(
                                "MCP 取消通知发送失败 (request_id={}): {}",
                                id,
                                e
                            );
                        }
                        Err(ToolError::Cancelled)
                    }
                    res = self.send_request_with_id(id, "tools/call", params) => res,
                }
            }
            None => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => Err(ToolError::Cancelled),
                    res = self.send_request_with_id(id, "tools/call", params) => res,
                }
            }
        };

        self.pending_requests.write().await.remove(&id);
        // 取消路径（token.cancelled / ext.cancelled 分支）会让 select! 直接 drop
        // send_request_with_id future，其内部的 router.unregister（等响应之后）不会
        // 执行，导致 router.pending 残留死条目（除非 server 回包否则永不清）。
        // unregister 是幂等的 HashMap::remove，这里统一兜底清理所有分支。
        self.router.unregister(id).await;

        match result {
            Ok(result) => {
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

    /// 取消指定请求
    ///
    /// M6 加固：按 MCP 协议规范，取消请求时不仅取消本地 token，
    /// 还需向 server 发送 `notifications/cancelled` 通知，
    /// 让 server 端能及时终止长任务并释放资源。
    ///
    /// 参数：
    /// - `id`: 要取消的请求 ID
    ///
    /// 返回：
    /// - `Ok(())`: 本地 token 已取消（通知发送失败仅记录警告，不影响本地取消语义）
    /// - `Err(RequestNotFound)`: 指定 ID 不在 pending_requests 中
    async fn cancel_request(&self, id: u64) -> ToolResult<()> {
        let token_opt = self.pending_requests.read().await.get(&id).cloned();
        match token_opt {
            Some(token) => {
                token.cancel();
                // 发送 MCP 协议取消通知（best-effort，失败不阻断本地取消）
                let params = serde_json::json!({
                    "requestId": id,
                    "reason": "client cancelled"
                });
                if let Err(e) = self
                    .send_notification("notifications/cancelled", Some(params))
                    .await
                {
                    tracing::warn!(
                        "MCP 服务器 '{}' 发送取消通知失败 (id={}): {}",
                        self.config.name,
                        id,
                        e
                    );
                }
                Ok(())
            }
            None => Err(ToolError::RequestNotFound(id.to_string())),
        }
    }

    /// 列出 MCP 服务器提供的资源（支持 cursor 分页）
    async fn list_resources_page(&mut self, cursor: Option<&str>) -> ToolResult<ResourcePage> {
        let result = self
            .send_request("resources/list", cursor_params(cursor))
            .await?;
        parse_resource_page(&result)
    }

    /// 列出 MCP 服务器提供的资源 URI 模板（支持 cursor 分页）
    async fn list_resource_templates_page(
        &mut self,
        cursor: Option<&str>,
    ) -> ToolResult<ResourceTemplatePage> {
        let result = self
            .send_request("resources/templates/list", cursor_params(cursor))
            .await?;
        parse_resource_template_page(&result)
    }

    /// 读取 MCP 资源
    async fn read_resource(&mut self, uri: &str) -> ToolResult<Vec<ResourceContent>> {
        let result = self
            .send_request(
                "resources/read",
                serde_json::json!({
                    "uri": uri,
                }),
            )
            .await?;
        let contents = result
            .get("contents")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(contents)
            .map_err(|e| ToolError::Internal(format!("解析资源内容失败: {}", e)))
    }

    /// 列出 MCP 服务器提供的提示词模板
    async fn list_prompts(&mut self) -> ToolResult<Vec<PromptInfo>> {
        let result = self
            .send_request("prompts/list", serde_json::json!({}))
            .await?;
        let prompts = result
            .get("prompts")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(prompts)
            .map_err(|e| ToolError::Internal(format!("解析提示词列表失败: {}", e)))
    }

    /// 获取 MCP 提示词模板
    async fn get_prompt(
        &mut self,
        name: &str,
        arguments: Option<serde_json::Value>,
    ) -> ToolResult<PromptResult> {
        let mut params = serde_json::json!({ "name": name });
        if let Some(args) = arguments {
            params["arguments"] = args;
        }
        let result = self.send_request("prompts/get", params).await?;
        serde_json::from_value(result)
            .map_err(|e| ToolError::Internal(format!("解析提示词结果失败: {}", e)))
    }

    /// 发送 JSON-RPC 请求并获取响应（自动分配请求 ID）
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> ToolResult<serde_json::Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send_request_with_id(id, method, params).await
    }

    /// 发送 JSON-RPC 请求并获取响应（使用指定请求 ID）
    async fn send_request_with_id(
        &self,
        id: u64,
        method: &str,
        params: serde_json::Value,
    ) -> ToolResult<serde_json::Value> {
        let stdin = self
            .stdin
            .as_ref()
            .ok_or_else(|| ToolError::Internal("MCP 服务器未启动（stdin 不可用）".to_string()))?;

        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params: Some(params),
        };

        let mut request_line = serde_json::to_string(&request)
            .map_err(|e| ToolError::Internal(format!("序列化 JSON-RPC 请求失败: {}", e)))?;
        request_line.push('\n');

        // 先注册再写 stdin：常驻 reader 随时可能读到响应，注册晚一拍就会丢。
        // 局部绑定让注册调用保持单行：接线契约靠这行守注册点，
        // rustfmt 若把它折成 `.router` / `.register(id)` 两行会令门禁静默失效。
        let router = self.router.clone();
        let rx = router.register(id).await.map_err(ToolError::Internal)?;

        {
            let mut stdin_guard = stdin.lock().await;
            if let Err(e) = stdin_guard.write_all(request_line.as_bytes()).await {
                self.router.unregister(id).await;
                return Err(ToolError::Internal(format!(
                    "写入 MCP 服务器 stdin 失败: {}",
                    e
                )));
            }
            if let Err(e) = stdin_guard.flush().await {
                self.router.unregister(id).await;
                return Err(ToolError::Internal(format!(
                    "flush MCP 服务器 stdin 失败: {}",
                    e
                )));
            }
        }

        tracing::debug!("MCP 发送请求: method={}, id={}", method, id);

        // 通知由常驻 reader 实时处理，这里只等属于自己的那条响应。
        // 300s 兜底口径不变（真正的总预算由 executor 侧超时截断）。
        let received = tokio::time::timeout(std::time::Duration::from_secs(300), rx).await;
        // 成功 / 超时 / 取消都要摘掉注册，避免 router 表随会话常驻。
        self.router.unregister(id).await;

        let message = received
            .map_err(|_| {
                ToolError::TimeoutError(format!("等待 MCP 服务器响应超时 (method={})", method))
            })?
            .map_err(|_| {
                ToolError::Internal(format!("MCP stdio reader 已退出 (method={})", method))
            })?;

        let value = match message {
            stdio_reader::ReaderMessage::Response(v) => v,
            stdio_reader::ReaderMessage::Closed(reason) => return Err(ToolError::Internal(reason)),
            stdio_reader::ReaderMessage::ParseError(e) => return Err(ToolError::Internal(e)),
        };

        // 防御乱序/异常服务器：投递过来的响应仍要核对 id。
        let resp_id = value.get("id").cloned();
        if !resp_id.as_ref().is_some_and(|v| jsonrpc_id_matches(v, id)) {
            return Err(ToolError::Internal(format!(
                "MCP 响应 ID 不匹配: 请求 id={}, 响应 id={:?}",
                id, resp_id
            )));
        }

        let response: JsonRpcResponse = serde_json::from_value(value)
            .map_err(|e| ToolError::Internal(format!("解析 MCP 服务器响应失败: {}", e)))?;

        if response.jsonrpc != "2.0" {
            tracing::warn!(
                "MCP 服务器返回非 2.0 版本的 JSON-RPC 响应: {}",
                response.jsonrpc
            );
        }

        // 检查是否有错误
        if let Some(error) = response.error {
            // 使用错误码和附加数据构造更详细的错误消息
            let mut error_msg = format!("MCP 服务器返回错误 (code={}", error.code);
            if let Some(ref data) = error.data {
                error_msg.push_str(&format!(", data={}", data));
            }
            error_msg.push_str(&format!("): {}", error.message));

            // 验证响应 ID 与请求 ID 匹配（兼容数字与字符串两种 id 形态）
            if let Some(resp_id) = response.id {
                if !jsonrpc_id_matches(&resp_id, id) {
                    tracing::warn!("MCP 响应 ID 不匹配: 请求 id={}, 响应 id={}", id, resp_id);
                }
            }

            return Err(ToolError::ExecutionFailed {
                tool: method.to_string(),
                message: error_msg,
            });
        }

        response
            .result
            .ok_or_else(|| ToolError::Internal(format!("MCP 服务器返回空结果 (method={})", method)))
    }

    /// 发送 JSON-RPC 通知（不期望响应）
    async fn send_notification(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> ToolResult<()> {
        let stdin = self
            .stdin
            .as_ref()
            .ok_or_else(|| ToolError::Internal("MCP 服务器未启动（stdin 不可用）".to_string()))?;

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

    /// 设置服务器日志级别
    ///
    /// 调用 `logging/setLogLevel` 请求，让服务器按指定级别发送 `notifications/message` 通知。
    /// 支持的级别：debug, info, notice, warning, error, critical, alert, emergency。
    pub async fn set_log_level(&mut self, level: &str) -> ToolResult<()> {
        self.send_request("logging/setLogLevel", serde_json::json!({ "level": level }))
            .await?;
        tracing::info!(
            "MCP 服务器 '{}' 日志级别已设置为: {}",
            self.config.name,
            level
        );
        Ok(())
    }

    /// 从服务器获取工具列表
    /// R17-BUG-009: 重命名为 fetch_tool_list，避免与公共 list_tools 方法混淆
    async fn fetch_tool_list(&self) -> ToolResult<Vec<McpTool>> {
        let result = self
            .send_request("tools/list", serde_json::json!({}))
            .await?;

        let tools_value = result
            .get("tools")
            .ok_or_else(|| ToolError::Internal("MCP tools/list 响应缺少 tools 字段".to_string()))?;

        let tools: Vec<McpTool> = serde_json::from_value(tools_value.clone())
            .map_err(|e| ToolError::Internal(format!("解析 MCP 工具列表失败: {}", e)))?;

        Ok(tools)
    }

    /// 启动/握手失败时的可读诊断（v1.0.461）。
    ///
    /// 30 秒超时时调用方只能看到干巴巴的"启动超时"，但真正原因几乎都在子进程
    /// 状态 / stderr 里：npx 包名 404、node/uvx 未安装、首次下载慢、Key 缺失。
    /// 这里汇总退出码与 stderr 尾部，并对高频错误附中文排查建议。
    /// 必须在进程仍存活（[`Self::stop`] 之前）时调用。
    pub(crate) async fn failure_diagnostic(&mut self) -> String {
        let mut parts: Vec<String> = Vec::new();

        // ① 子进程是否已退出（退出码）
        let exit_code = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(status.code().unwrap_or(-1)),
                _ => None,
            },
            None => Some(-1),
        };
        match exit_code {
            Some(code) => parts.push(format!(
                "子进程已退出（退出码 {code}）——通常是命令本身报错（包名错误 / 未安装 / 缺少 Key）"
            )),
            None => parts.push("子进程仍在运行但 30 秒内未完成 MCP 握手".to_string()),
        }

        // ② stderr 尾部（限长，按字符边界截断避免劈开中文）
        let stderr_tail = {
            let empty = Arc::new(Mutex::new(String::new()));
            let full = self
                .stderr_output
                .as_ref()
                .unwrap_or(&empty)
                .lock()
                .await
                .clone();
            const MAX_CHARS: usize = 600;
            if full.chars().count() > MAX_CHARS {
                let skip = full.chars().count() - MAX_CHARS;
                full.chars().skip(skip).collect::<String>()
            } else {
                full
            }
        };

        // ③ 高频错误的中文排查建议（基于 stderr 文本匹配）
        let lower = stderr_tail.to_lowercase();
        let mut hints: Vec<&str> = Vec::new();
        if lower.contains("404")
            || lower.contains("is not in this registry")
            || lower.contains("could not determine executable")
            || lower.contains("nonexecutable")
        {
            hints.push("包名可能写错或不存在于包源，请核对命令/参数中的包名（Tavily 官方 npm 包名是 tavily-mcp，而非 @tavily/mcp）");
        }
        if lower.contains("program not found")
            || lower.contains("no such file")
            || lower.contains("系统找不到")
            || lower.contains("not recognized as")
        {
            hints.push("启动命令未找到：请确认已安装 node/npx（npm 类服务器）或 uv/uvx（Python 类服务器）且在 PATH 中，安装后需重启本应用");
        }
        if lower.contains("api key")
            || lower.contains("api_key")
            || lower.contains("tavily_api_key")
        {
            hints.push("服务器报 API Key 缺失或无效，请在环境变量中补全对应的 Key");
        }
        if exit_code.is_none() && stderr_tail.trim().is_empty() {
            hints.push("首次通过 npx/uvx 拉取服务器可能耗时较长，请确认网络可访问对应包源后重试");
        }

        if stderr_tail.trim().is_empty() {
            parts.push("stderr 无输出".to_string());
        } else {
            parts.push(format!("stderr（尾部）：{}", stderr_tail.trim()));
        }
        for h in hints {
            parts.push(format!("排查建议：{h}"));
        }
        parts.join("\n")
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        // reader 任务只持有 router / 通道 / stderr 缓冲，不持有 client 本身，
        // 因此不会阻止 Drop；先 abort 再终止进程树，顺序不影响进程回收。
        self.abort_reader();
        if let Some(mut child) = self.child.take() {
            // 终止整棵进程树，防止只 kill 直接子进程而留下孙子进程
            child.terminate_tree();
            // R3b-9: 在独立线程中等待子进程退出，避免阻塞 drop 调用线程。
            // drop 可能在 async executor 线程上执行，原实现最多阻塞 100ms
            // 会导致 tokio 运行时延迟尖峰。改为 spawn 独立线程带超时等待，
            // 既避免僵尸进程又不阻塞 executor。
            std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                while std::time::Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => return,
                    }
                }
                // 超时后最后尝试强制 kill + 非阻塞回收
                let _ = child.start_kill();
                let _ = child.try_wait();
            });
        }
    }
}

// =============================================================================
// HTTP+SSE MCP 客户端
// =============================================================================

/// MCP HTTP+SSE 传输客户端
///
/// 实现 MCP 协议的 Streamable HTTP 传输（2025-03-26 规范）。
/// 通过 HTTP POST 发送 JSON-RPC 请求，支持 JSON 响应和 SSE 响应。
pub struct McpHttpClient {
    /// 服务器 URL
    server_url: String,
    /// 自定义请求头
    headers: HashMap<String, String>,
    /// HTTP 客户端
    client: reqwest::Client,
    /// 请求 ID 计数器
    next_id: u64,
    /// 会话 ID（服务器返回）
    session_id: Option<String>,
    /// initialize 协商后确认的协议版本（HTTP 请求头需要）
    ///
    /// `None` 表示服务端未返回可识别版本 —— 此时不发 `MCP-Protocol-Version`，
    /// 以兼容不严格实现协商的老服务器。
    protocol_version: Option<String>,
    /// 工具表变更通知代次（SSE 事件流里推送的 notifications/tools/list_changed）
    tool_list_generation: ToolListGeneration,
}

/// 校验 MCP HTTP 服务器 URL
///
/// 仅允许 http/https 协议，阻止 file://、ftp:// 等非 HTTP 协议。
/// `allow_internal=false`（默认，面向来自外部文档/模型生成的地址）时，
/// 还通过 SSRF 校验拒绝指向内网、本地回环及云元数据端点的地址；
/// `allow_internal=true` 用于用户在设置中显式配置的可信服务器
/// （如本机自建 OpenViking `http://127.0.0.1:1933/mcp`）。
fn validate_mcp_url(url: &str, allow_internal: bool) -> ToolResult<()> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| ToolError::Internal(format!("MCP 服务器 URL 无效: {} ({})", url, e)))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ToolError::Internal(format!(
            "MCP 服务器 URL 必须使用 HTTP(S) 协议: {}",
            url
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| ToolError::Internal(format!("MCP 服务器 URL 缺少主机: {}", url)))?;
    if !allow_internal && crate::executor::is_internal_address(host, true) {
        return Err(ToolError::Internal(format!(
            "MCP 服务器 URL 指向内网或元数据地址，存在 SSRF 风险: {}",
            url
        )));
    }
    Ok(())
}

/// HTTP 客户端兜底总超时（秒）。必须高于执行器默认 MCP 预算（120s），
/// 否则慢工具/长 SSE 流会在 60s 被传输层截断，走不到执行器的超时处理。
const HTTP_TRANSPORT_TIMEOUT_SECS: u64 = 300;
/// 控制面请求（initialize / tools-list 等）的每次请求超时。
const HTTP_CONTROL_TIMEOUT_SECS: u64 = 60;
/// TCP 连接超时。
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 10;

/// 校验 HTTP JSON 响应确实是本次请求的响应。
///
/// 通知（带 `method`）没有 id，由调用方先行处理；其余响应必须有 id 且
/// 与请求 id 匹配，否则说明服务端错配（复用连接/多路复用 bug），不能把
/// 别的请求的 result 当成自己的。
fn validate_jsonrpc_response_id(data: &serde_json::Value, expected: u64) -> ToolResult<()> {
    if data.get("method").is_some() {
        return Ok(());
    }
    match data.get("id") {
        Some(resp_id) if jsonrpc_id_matches(resp_id, expected) => Ok(()),
        Some(resp_id) => Err(ToolError::Internal(format!(
            "MCP HTTP 响应 id 不匹配: 期望 {}，实际 {}",
            expected, resp_id
        ))),
        None => Err(ToolError::Internal(format!(
            "MCP HTTP 响应缺少 id: {}",
            data
        ))),
    }
}

/// 校验 HTTP 通知被服务器接受（2xx）；MCP HTTP 传输要求 202 Accepted。
fn ensure_notification_accepted(
    method: &str,
    status: reqwest::StatusCode,
    body: &str,
) -> ToolResult<()> {
    if status.is_success() {
        return Ok(());
    }
    Err(ToolError::Internal(format!(
        "MCP 服务器拒绝 HTTP 通知 {}: HTTP {} - {}",
        method,
        status,
        body.chars().take(200).collect::<String>()
    )))
}

impl McpHttpClient {
    /// 内部构造器：allow_internal=true 时放行用户显式配置的内网/回环地址
    fn build(
        server_url: String,
        headers: HashMap<String, String>,
        allow_internal: bool,
    ) -> ToolResult<Self> {
        validate_mcp_url(&server_url, allow_internal)?;
        // 重定向逐跳复校：旧实现用默认策略（自动跟随最多 10 跳），只校验了初始
        // URL，服务器/中间人可 307/308 把请求改送到内网或云元数据地址（SSRF）。
        let build_client = || {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(HTTP_TRANSPORT_TIMEOUT_SECS))
                .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
                .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                    if attempt.previous().len() >= 5 {
                        return attempt.error("MCP 服务器重定向次数过多");
                    }
                    match validate_mcp_url(attempt.url().as_str(), allow_internal) {
                        Ok(()) => attempt.follow(),
                        Err(e) => attempt.error(e.to_string()),
                    }
                }))
                .build()
        };
        let client = build_client().or_else(|_| build_client()).map_err(|e| {
            // 2027-01-02 审计：原先 build 失败会退回 `reqwest::Client::new()`（fail-open），
            // 丢掉逐跳重定向复校（SSRF）与超时设置。改为向上返回错误。
            ToolError::Internal(format!(
                "初始化 MCP HTTP 客户端失败（TLS/网络配置异常）: {e}"
            ))
        })?;
        Ok(Self {
            server_url,
            headers,
            client,
            next_id: 1,
            session_id: None,
            protocol_version: None,
            tool_list_generation: ToolListGeneration::default(),
        })
    }

    /// 当前工具表变更代次（供宿主与协议一致性套件读取）
    pub fn tool_list_generation(&self) -> u64 {
        self.tool_list_generation.get()
    }

    /// 创建新的 HTTP MCP 客户端（启用 SSRF 内网拦截）
    pub fn new(server_url: String) -> ToolResult<Self> {
        Self::build(server_url, HashMap::new(), false)
    }

    /// 创建带自定义请求头的 HTTP MCP 客户端（启用 SSRF 内网拦截）
    pub fn with_headers(server_url: String, headers: HashMap<String, String>) -> ToolResult<Self> {
        Self::build(server_url, headers, false)
    }

    /// 创建用户显式配置的可信 HTTP MCP 客户端（允许 127.0.0.1/内网地址）
    ///
    /// 用于设置页/插件目录中由用户亲自填写的服务器（如本机自建的
    /// OpenViking `http://127.0.0.1:1933/mcp`）。仍强制 http/https。
    pub fn with_headers_trusted(
        server_url: String,
        headers: HashMap<String, String>,
    ) -> ToolResult<Self> {
        Self::build(server_url, headers, true)
    }

    /// 初始化连接
    pub async fn initialize(&mut self) -> ToolResult<()> {
        let result = self
            .send_request("initialize", client_initialize_params())
            .await?;

        tracing::debug!("MCP HTTP initialize 响应: {:?}", result);

        // 握手响应必须消费：协商后的版本决定后续请求要不要带
        // `MCP-Protocol-Version`（2025-06-18 起为 HTTP 传输的必需头）。
        match accept_server_protocol_version(&result) {
            Some(v) => {
                tracing::debug!("MCP HTTP 协议版本协商结果: {}", v);
                self.protocol_version = Some(v.to_string());
            }
            None => tracing::warn!(
                "MCP HTTP 服务器未返回可识别的 protocolVersion（响应: {:?}），\
                 后续请求不带版本头，按兼容模式继续",
                result.get("protocolVersion")
            ),
        }

        // 发送 initialized 通知
        self.send_notification("notifications/initialized", serde_json::json!({}))
            .await?;

        tracing::info!("MCP HTTP 客户端已初始化，连接到: {}", self.server_url);
        Ok(())
    }

    /// 协商确认的协议版本（未协商成功时为 `None`）
    pub fn negotiated_protocol_version(&self) -> Option<&str> {
        self.protocol_version.as_deref()
    }

    /// 发送 JSON-RPC 请求
    async fn send_request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> ToolResult<serde_json::Value> {
        let id = self.next_id;
        self.next_id += 1;

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let mut builder = self
            .client
            .post(&self.server_url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&request)
            // tools/call 可能长跑（SSE 流式）：传输层用 300s 兜底，语义超时由
            // 执行器（默认 120s）控制；控制面请求保持 60s，避免服务器无响应时
            // 握手/刷新长期挂起。
            .timeout(if method == "tools/call" {
                std::time::Duration::from_secs(HTTP_TRANSPORT_TIMEOUT_SECS)
            } else {
                std::time::Duration::from_secs(HTTP_CONTROL_TIMEOUT_SECS)
            });

        // 添加会话 ID
        if let Some(ref session_id) = self.session_id {
            builder = builder.header("mcp-session-id", session_id);
        }

        // 协议版本头（2025-06-18 起 HTTP 传输必需）：initialize 期间尚未协商，
        // 字段为 None，故握手请求本身不会带这个头。
        if let Some(ref version) = self.protocol_version {
            builder = builder.header("MCP-Protocol-Version", version);
        }

        // 添加自定义请求头
        for (key, value) in &self.headers {
            builder = builder.header(key.as_str(), value.as_str());
        }

        let response = builder
            .send()
            .await
            .map_err(|e| ToolError::Internal(format!("HTTP 请求失败: {}", e)))?;

        // 检查 HTTP 状态码，非 2xx 视为错误
        if !response.status().is_success() {
            let status = response.status();
            // R12-DEEP-002: 不再 unwrap_or_default 吞噬 body 读取失败。
            // 读取失败时记录 warn 便于诊断（如网络中断、连接被重置等）。
            let body = match response.text().await {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("MCP 服务器返回 HTTP {} 且响应体读取失败: {}", status, e);
                    String::new()
                }
            };
            return Err(ToolError::Internal(format!(
                "MCP 服务器返回 HTTP 错误: {} - {}",
                status,
                body.chars().take(500).collect::<String>()
            )));
        }

        // 保存 session ID
        if let Some(sid) = response.headers().get("mcp-session-id") {
            self.session_id = sid.to_str().ok().map(|s| s.to_string());
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        if content_type.contains("text/event-stream") {
            // SSE 响应：解析事件流
            self.handle_sse_response(response, id).await
        } else {
            // JSON 响应
            let data: serde_json::Value = response
                .json()
                .await
                .map_err(|e| ToolError::Internal(format!("解析 HTTP 响应失败: {}", e)))?;

            // 少数实现会把通知塞进 POST 响应体；与 SSE 路径共用判定，避免吞掉。
            if let Some(notif_method) = data.get("method").and_then(|m| m.as_str()) {
                self.tool_list_generation.observe_notification(notif_method);
            }

            // JSON 路径同样必须校验 id：SSE 路径已在 handle_sse_event 中按
            // expected_id 过滤，HTTP JSON 路径旧实现直接取 result，服务端
            // 错配 id（或多路复用场景）时会把别的请求结果当成自己的。
            validate_jsonrpc_response_id(&data, id)?;

            if let Some(error) = data.get("error") {
                let msg = error
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误");
                return Err(ToolError::ExecutionFailed {
                    tool: method.to_string(),
                    message: format!("MCP 服务器返回错误: {}", msg),
                });
            }

            data.get("result").cloned().ok_or_else(|| {
                ToolError::Internal("MCP 响应未包含匹配 id 的 result/error".to_string())
            })
        }
    }

    /// 处理 SSE 响应
    ///
    /// `expected_id` 是本次请求的 JSON-RPC id：事件流里可能混入别的响应或
    /// 无 id 消息，只有 id 对得上的 `result` / `error` 才能当本次请求的结果。
    ///
    /// 旧实现有三处缺陷：
    /// 1. 每 chunk 各自做 `replace("\r\n", "\n")`：`\r` 和 `\n` 被 TCP 拆到
    ///    两个 chunk 时会变成 `\n\n`，凭空切出一个空事件；
    /// 2. 每 chunk 各自 `from_utf8_lossy`：一个多字节字符跨 chunk 会被替换成
    ///    U+FFFD，JSON 里的中文/emoji 因此损坏；
    /// 3. 流在最后一个事件没有以空行收尾时直接结束，该事件被静默丢弃，
    ///    调用方拿到 `Ok(Null)` 而不是结果（表现成工具返回空）。
    async fn handle_sse_response(
        &self,
        response: reqwest::Response,
        expected_id: u64,
    ) -> ToolResult<serde_json::Value> {
        let mut stream = response.bytes_stream();
        let mut raw: Vec<u8> = Vec::new();
        let mut result: Option<serde_json::Value> = None;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ToolError::Internal(format!("读取 SSE 失败: {}", e)))?;
            raw.extend_from_slice(&chunk);

            // 在字节层找事件边界，避免跨 chunk 的 UTF-8 字符被拆坏；
            // 边界判定容忍 CRLF / CR / LF 任意组合。
            while let Some((event_bytes, consumed)) = take_sse_event(&raw) {
                raw.drain(..consumed);
                // 事件内部此时才是完整 UTF-8，可以安全解码
                let event_text = String::from_utf8_lossy(&event_bytes);
                if let Some(value) = self.handle_sse_event(&event_text, expected_id, &mut result)? {
                    return Ok(value);
                }
            }
        }

        // 流结束：按 SSE 规范，未以空行收尾的最后一个事件仍然有效
        if !raw.is_empty() {
            let event_text = String::from_utf8_lossy(&raw);
            if let Some(value) = self.handle_sse_event(&event_text, expected_id, &mut result)? {
                return Ok(value);
            }
        }

        result.ok_or_else(|| {
            ToolError::Internal("MCP SSE 响应未包含匹配 id 的 result/error".to_string())
        })
    }

    /// 处理单个 SSE 事件文本；返回 `Some(value)` 表示本次请求已得到最终结果。
    fn handle_sse_event(
        &self,
        event_text: &str,
        expected_id: u64,
        result: &mut Option<serde_json::Value>,
    ) -> ToolResult<Option<serde_json::Value>> {
        // M2：事件内行边界按 SSE 规范统一切（\r\n / \r / \n）；多行 `data:`
        // 以 \n 拼接成单一负载后整体解析（EventSource 口径）。此前按 \n 逐行
        // 各自解析，多行 JSON 被拆碎后每行都解析失败、静默丢弃（工具返回
        // Ok(Null)）；事件内纯 \r 行边界也不切。
        let mut data_lines: Vec<&str> = Vec::new();
        for line in sse_event_lines(event_text) {
            if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.strip_prefix(' ').unwrap_or(data));
            }
        }
        if data_lines.is_empty() {
            return Ok(None);
        }
        // 拼接整体解析失败时退回逐行解析：兼容把多条 JSON-RPC 消息塞进同一
        // 事件 data 行的非规范服务器（旧实现逐行口径）。
        let joined = data_lines.join("\n");
        let mut payloads: Vec<&str> = Vec::new();
        if serde_json::from_str::<serde_json::Value>(&joined).is_ok() {
            payloads.push(joined.as_str());
        } else {
            payloads.extend(data_lines.iter().copied());
        }
        for data in payloads {
            let Ok(data_value) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            // SSE 事件流里的服务端通知：此前只认 result/error，
            // method 类消息被静默丢弃。工具表变更通知记入代次，
            // 由上层在轮次边界统一刷新。
            if let Some(notif_method) = data_value.get("method").and_then(|m| m.as_str()) {
                if self.tool_list_generation.observe_notification(notif_method) {
                    tracing::info!(
                        "MCP HTTP [{}] 工具表已变更，代次 -> {}",
                        self.server_url,
                        self.tool_list_generation.get()
                    );
                }
                continue;
            }
            // 只认本次请求 id 的响应；id 不匹配（或缺失）的消息不是给我们的。
            let Some(resp_id) = data_value.get("id") else {
                continue;
            };
            if !jsonrpc_id_matches(resp_id, expected_id) {
                continue;
            }
            // 检查是否有错误
            if let Some(error) = data_value.get("error") {
                let msg = error
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误");
                return Err(ToolError::ExecutionFailed {
                    tool: "sse".to_string(),
                    message: format!("MCP SSE 错误: {}", msg),
                });
            }
            if let Some(r) = data_value.get("result") {
                *result = Some(r.clone());
                return Ok(Some(r.clone()));
            }
        }
        Ok(None)
    }

    /// 发送 JSON-RPC 通知（无 id）
    async fn send_notification(&self, method: &str, params: serde_json::Value) -> ToolResult<()> {
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });

        let mut builder = self
            .client
            .post(&self.server_url)
            .header("content-type", "application/json")
            .json(&notification);

        if let Some(ref session_id) = self.session_id {
            builder = builder.header("mcp-session-id", session_id);
        }

        // 协议版本头（2025-06-18 起 HTTP 传输必需）：initialize 期间尚未协商，
        // 字段为 None，故握手请求本身不会带这个头。
        if let Some(ref version) = self.protocol_version {
            builder = builder.header("MCP-Protocol-Version", version);
        }

        // 添加自定义请求头
        for (key, value) in &self.headers {
            builder = builder.header(key.as_str(), value.as_str());
        }

        let response = builder
            .send()
            .await
            .map_err(|e| ToolError::Internal(format!("发送 HTTP 通知失败: {}", e)))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            ensure_notification_accepted(method, status, &body)?;
        }

        tracing::debug!("MCP HTTP 发送通知: method={}", method);
        Ok(())
    }

    /// 设置服务器日志级别
    ///
    /// 调用 `logging/setLogLevel` 请求，让服务器按指定级别发送 `notifications/message` 通知。
    pub async fn set_log_level(&mut self, level: &str) -> ToolResult<()> {
        self.send_request("logging/setLogLevel", serde_json::json!({ "level": level }))
            .await?;
        tracing::info!("MCP HTTP 服务器日志级别已设置为: {}", level);
        Ok(())
    }

    /// 获取工具列表
    ///
    /// R17-BUG-009: 重命名为 list_tools，与 McpClient::list_tools 和
    /// list_resources/list_prompts 命名约定对齐。
    pub async fn list_tools(&mut self) -> ToolResult<Vec<McpTool>> {
        let result = self
            .send_request("tools/list", serde_json::json!({}))
            .await?;
        let tools = result
            .get("tools")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(tools)
            .map_err(|e| ToolError::Internal(format!("解析工具列表失败: {}", e)))
    }

    /// 调用工具
    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        match self
            .send_request(
                "tools/call",
                serde_json::json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await
        {
            Ok(result) => {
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

    /// 列出资源（支持 cursor 分页）
    pub async fn list_resources_page(&mut self, cursor: Option<&str>) -> ToolResult<ResourcePage> {
        let result = self
            .send_request("resources/list", cursor_params(cursor))
            .await?;
        parse_resource_page(&result)
    }

    /// 列出资源模板（支持 cursor 分页）
    pub async fn list_resource_templates_page(
        &mut self,
        cursor: Option<&str>,
    ) -> ToolResult<ResourceTemplatePage> {
        let result = self
            .send_request("resources/templates/list", cursor_params(cursor))
            .await?;
        parse_resource_template_page(&result)
    }

    /// 读取资源
    pub async fn read_resource(&mut self, uri: &str) -> ToolResult<Vec<ResourceContent>> {
        let result = self
            .send_request("resources/read", serde_json::json!({"uri": uri}))
            .await?;
        let contents = result
            .get("contents")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(contents)
            .map_err(|e| ToolError::Internal(format!("解析资源内容失败: {}", e)))
    }

    /// 列出提示词
    pub async fn list_prompts(&mut self) -> ToolResult<Vec<PromptInfo>> {
        let result = self
            .send_request("prompts/list", serde_json::json!({}))
            .await?;
        let prompts = result
            .get("prompts")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(prompts)
            .map_err(|e| ToolError::Internal(format!("解析提示词列表失败: {}", e)))
    }

    /// 获取提示词
    pub async fn get_prompt(
        &mut self,
        name: &str,
        arguments: Option<serde_json::Value>,
    ) -> ToolResult<PromptResult> {
        let mut params = serde_json::json!({"name": name});
        if let Some(args) = arguments {
            params["arguments"] = args;
        }
        let result = self.send_request("prompts/get", params).await?;
        serde_json::from_value(result)
            .map_err(|e| ToolError::Internal(format!("解析提示词结果失败: {}", e)))
    }
}

// =============================================================================
// 统一 MCP 客户端（支持 stdio 和 HTTP 传输）
// =============================================================================

/// MCP 客户端
///
/// 统一接口，支持 stdio 和 HTTP 两种传输方式。
/// 根据配置自动选择传输方式。
pub struct McpClient {
    /// 服务器名称（用于标识和工具名前缀）
    server_name: String,
    /// 内部传输客户端
    inner: McpClientInner,
    /// 健康状态标志（health_check 失败后标记为 false，成功后标记为 true）
    healthy: bool,
    /// 最近一次 ensure_connected 重连失败记录
    ///
    /// 记录失败时间和错误消息。在 `ENSURE_CONNECT_COOLDOWN_SECS` 冷却期内，
    /// `ensure_connected` 直接返回缓存的错误，避免每次工具调用都触发昂贵的重连。
    /// watchdog 重连成功后会通过 `clear_connect_failure` 清除此记录。
    last_connect_failure: Option<ConnectFailureRecord>,
}

/// 连接失败记录
#[derive(Debug, Clone)]
struct ConnectFailureRecord {
    /// 失败发生的时间
    at: std::time::Instant,
    /// 失败的错误消息（缓存返回给调用方）
    error: String,
}

/// ensure_connected 失败后的冷却期（秒）
///
/// 在冷却期内跳过重连尝试
/// 避免不可用的 MCP 服务器持续拖慢工具执行。
const ENSURE_CONNECT_COOLDOWN_SECS: u64 = 30;

/// 共享的单个 MCP 客户端（Arc<Mutex<>> 包装，支持细粒度并发）
pub type SharedMcpClient = std::sync::Arc<tokio::sync::Mutex<McpClient>>;

/// 共享的 MCP 客户端列表（全局 Vec 的 Arc<Mutex<>> 包装）
pub type SharedMcpClients = std::sync::Arc<tokio::sync::Mutex<Vec<SharedMcpClient>>>;

/// MCP 客户端内部传输
enum McpClientInner {
    /// stdio 传输
    Stdio(Box<StdioMcpClient>),
    /// HTTP 传输
    Http(McpHttpClient),
}

impl McpClient {
    /// 创建新的 stdio MCP 客户端（向后兼容）
    pub fn new(config: McpServerConfig) -> Self {
        let name = config.name.clone();
        Self {
            server_name: name,
            inner: McpClientInner::Stdio(Box::new(StdioMcpClient::new(config))),
            healthy: true,
            last_connect_failure: None,
        }
    }

    /// 根据传输配置创建 MCP 客户端（HTTP 启用 SSRF 内网拦截）
    pub fn from_transport_config(config: &McpTransportConfig) -> ToolResult<Self> {
        Self::from_transport_config_with_options(config, false)
    }

    /// 根据传输配置创建 MCP 客户端。
    ///
    /// `trusted=true` 时 HTTP 目标允许内网/回环地址，用于用户在设置中
    /// 显式配置的服务器（如本机自建 OpenViking）。
    pub fn from_transport_config_with_options(
        config: &McpTransportConfig,
        trusted: bool,
    ) -> ToolResult<Self> {
        match config {
            McpTransportConfig::Stdio { command, args, env } => {
                let server_config = McpServerConfig {
                    name: "stdio-server".to_string(),
                    command: command.clone(),
                    args: args.clone(),
                    env: env.clone(),
                    auto_connect: true,
                };
                Ok(Self {
                    server_name: "stdio-server".to_string(),
                    inner: McpClientInner::Stdio(Box::new(StdioMcpClient::new(server_config))),
                    healthy: true,
                    last_connect_failure: None,
                })
            }
            McpTransportConfig::Http { url, headers } => {
                let http_client = if trusted {
                    McpHttpClient::with_headers_trusted(url.clone(), headers.clone())?
                } else {
                    McpHttpClient::with_headers(url.clone(), headers.clone())?
                };
                Ok(Self {
                    server_name: "http-server".to_string(),
                    inner: McpClientInner::Http(http_client),
                    healthy: true,
                    last_connect_failure: None,
                })
            }
        }
    }

    /// 用户显式配置的可信传输（允许 HTTP 指向 127.0.0.1/内网）
    pub fn from_transport_config_trusted(config: &McpTransportConfig) -> ToolResult<Self> {
        Self::from_transport_config_with_options(config, true)
    }

    /// 获取服务器名称
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// 设置服务器名称
    pub fn set_server_name(&mut self, name: String) {
        self.server_name = name;
    }

    /// 两种传输共用的代次句柄
    fn tool_list_generation_handle(&self) -> &ToolListGeneration {
        match &self.inner {
            McpClientInner::Stdio(client) => &client.tool_list_generation,
            McpClientInner::Http(client) => &client.tool_list_generation,
        }
    }

    /// 当前工具表变更代次（stdio / HTTP 两种传输统一口径）。
    ///
    /// 上层 `AgentLoop::poll_mcp_tool_changes` 在轮次边界比对所有客户端的
    /// 代次之和；变化即重新 `tools/list` 并重建工具表。
    pub fn tool_list_generation(&self) -> u64 {
        self.tool_list_generation_handle().get()
    }

    /// 宿主主动标记「工具表可能已变」，下个轮次边界会重新拉取。
    ///
    /// 用于配置热重载 / 用户手动刷新等没有服务端通知、但确实该重查的场景；
    /// 与服务端推送的 `notifications/tools/list_changed` 共用同一代次。
    pub fn mark_tool_list_changed(&self) {
        self.tool_list_generation_handle()
            .observe_notification("notifications/tools/list_changed");
    }

    /// 启动 MCP 客户端并初始化
    pub async fn start(&mut self) -> ToolResult<()> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.start().await,
            McpClientInner::Http(client) => client.initialize().await,
        }
    }

    /// 启动/握手失败后的诊断信息（v1.0.461）。
    ///
    /// 仅 stdio 传输有子进程/stderr 可查；HTTP 传输返回空串（调用方回退到
    /// 原有的通用错误文案）。必须在 [`Self::stop`] 之前调用。
    pub async fn start_failure_hint(&mut self) -> String {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.failure_diagnostic().await,
            McpClientInner::Http(_) => String::new(),
        }
    }

    /// 停止 MCP 客户端
    pub async fn stop(&mut self) -> ToolResult<()> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.stop().await,
            McpClientInner::Http(_) => {
                // HTTP 客户端无需显式停止
                tracing::info!("MCP HTTP 客户端已断开");
                Ok(())
            }
        }
    }

    /// 检查 MCP 服务器是否存活
    ///
    /// 对于 stdio 客户端，检查子进程是否仍在运行；
    /// 对于 HTTP 客户端，总是返回 true（HTTP 是无状态连接，实际可用性在调用时体现）。
    pub fn is_alive(&mut self) -> bool {
        match &mut self.inner {
            McpClientInner::Stdio(client) => {
                // 通过访问 child 字段检查进程状态
                // child 是 Option<Child>，如果为 None 说明已停止
                // 如果 Some，用 try_wait 检查是否已退出
                client.is_process_alive()
            }
            McpClientInner::Http(_) => true,
        }
    }

    /// 健康检查：检查服务器存活状态，对已死亡的 stdio 服务器尝试指数退避重连
    ///
    /// 返回 true 表示服务器可用（存活或重启成功），false 表示不可用。
    /// 重连采用指数退避策略：最多 3 次重试，延迟分别为 0s（首次立即重试）、1s、2s。
    /// 成功后 `self.healthy` 置为 true，失败后置为 false。
    pub async fn health_check(&mut self) -> bool {
        if self.is_alive() {
            self.healthy = true;
            return true;
        }

        // 进程已死，尝试指数退避重连
        tracing::warn!(
            "MCP 服务器 [{}] 进程已退出，尝试指数退避重连",
            self.server_name
        );

        // 先清理旧状态
        if let Err(e) = self.stop().await {
            tracing::warn!("清理旧 MCP 会话失败（可忽略）: {}", e);
        }

        // 指数退避重连：3 次重试，延迟 0s（首次）→ 1s → 2s
        let max_retries = 3u32;
        for attempt in 1..=max_retries {
            if attempt > 1 {
                let delay = std::time::Duration::from_secs(1u64 << (attempt - 2));
                tracing::debug!(
                    "MCP 服务器 [{}] 第 {} 次重试前等待 {:?}",
                    self.server_name,
                    attempt,
                    delay
                );
                tokio::time::sleep(delay).await;
            }

            match self.start().await {
                Ok(()) => {
                    self.healthy = true;
                    tracing::info!(
                        "MCP 服务器 [{}] 第 {}/{} 次重连成功",
                        self.server_name,
                        attempt,
                        max_retries
                    );
                    return true;
                }
                Err(e) => {
                    tracing::warn!(
                        "MCP 服务器 [{}] 第 {}/{} 次重连失败: {}",
                        self.server_name,
                        attempt,
                        max_retries,
                        e
                    );
                    // 清理失败状态，为下次重试做准备
                    if let Err(stop_err) = self.stop().await {
                        tracing::debug!(
                            "MCP 服务器 [{}] 重试间清理失败（可忽略）: {}",
                            self.server_name,
                            stop_err
                        );
                    }
                }
            }
        }

        self.healthy = false;
        tracing::error!(
            "MCP 服务器 [{}] 指数退避重连全部失败（{} 次），标记为不健康",
            self.server_name,
            max_retries
        );
        false
    }

    /// 获取健康状态标志（不触发实际检查）
    ///
    /// 返回最近一次 `health_check` 的结果。初始为 true，检查失败后置为 false。
    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    /// 标记客户端为不健康状态
    ///
    /// 供外部组件（如调用超时、协议错误时）主动标记，避免反复尝试已知不可用的服务器。
    pub fn mark_unhealthy(&mut self) {
        self.healthy = false;
    }

    /// 尝试基于进程存活状态恢复健康标志
    ///
    /// 仅供 watchdog 在 `is_alive()` 已返回 true 的路径上调用：
    /// - stdio 客户端：进程存活即可信，设置 `healthy = true` 并返回 true。
    /// - HTTP 客户端：`is_alive()` 总是返回 true，但无法据此判定实际可用性，
    ///   因此不修改 `healthy` 字段，返回 false（保持外部 mark_unhealthy 的结果，
    ///   等待实际工具调用验证后再由调用方设置）。
    pub fn try_recover_health(&mut self) -> bool {
        match &self.inner {
            McpClientInner::Stdio(_) => {
                self.healthy = true;
                true
            }
            McpClientInner::Http(_) => false,
        }
    }

    /// 列出可用工具
    pub async fn list_tools(&mut self) -> ToolResult<Vec<McpTool>> {
        // 调用前确保连接存活
        self.ensure_connected().await?;
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.list_tools().await,
            McpClientInner::Http(client) => client.list_tools().await,
        }
    }

    /// 调用工具
    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        // 调用前确保连接存活
        self.ensure_connected().await?;
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.call_tool(name, arguments).await,
            McpClientInner::Http(client) => client.call_tool(name, arguments).await,
        }
    }

    /// 确保 MCP 服务器已连接（+ `recent_failure`）
    ///
    /// 在 `call_tool` / `list_tools` 前调用。如果进程已死，尝试重连。
    /// 重连带 30 秒超时边界，永不挂死。
    ///
    /// - 进程存活：直接返回 Ok
    /// - 进程已死：尝试 `stop` + `start`（30 秒超时），失败则返回错误
    /// - HTTP 客户端：总是返回 Ok（HTTP 是无状态连接）
    ///
    /// # 近期失败跳过
    ///
    /// 如果上次 `ensure_connected` 重连失败且在 `ENSURE_CONNECT_COOLDOWN_SECS`
    /// 冷却期内，直接返回缓存的错误，不触发昂贵的重连尝试。
    /// 这避免了不可用的 MCP 服务器在每次工具调用时都拖慢执行。
    /// watchdog 后台重连成功后会调用 `clear_connect_failure` 清除失败记录。
    async fn ensure_connected(&mut self) -> ToolResult<()> {
        if self.is_alive() {
            return Ok(());
        }

        // 检查是否在冷却期内
        if let Some(failure) = &self.last_connect_failure {
            let elapsed = failure.at.elapsed();
            let cooldown = std::time::Duration::from_secs(ENSURE_CONNECT_COOLDOWN_SECS);
            if elapsed < cooldown {
                let remaining = cooldown - elapsed;
                tracing::debug!(
                    "MCP: 跳过 '{}' 的重连（上次失败 {}s 前，冷却期剩余 {}s）",
                    self.server_name,
                    elapsed.as_secs(),
                    remaining.as_secs()
                );
                return Err(crate::error::ToolError::Internal(format!(
                    "MCP 服务器 '{}' 近期重连失败（{}s 前），冷却期内跳过重连：{}",
                    self.server_name,
                    elapsed.as_secs(),
                    failure.error
                )));
            }
        }

        // 进程已死，尝试重连
        tracing::warn!(
            "MCP 服务器 [{}] 连接已断开，尝试重连（30秒超时）",
            self.server_name
        );

        // 先清理旧状态
        if let Err(e) = self.stop().await {
            tracing::debug!("清理旧 MCP 会话失败（可忽略）: {}", e);
        }

        // 带超时的重连
        const RECONNECT_TIMEOUT_SECS: u64 = 30;
        match tokio::time::timeout(
            std::time::Duration::from_secs(RECONNECT_TIMEOUT_SECS),
            self.start(),
        )
        .await
        {
            Ok(Ok(())) => {
                tracing::info!("MCP 服务器 [{}] 重连成功", self.server_name);
                self.healthy = true;
                // 重连成功，清除失败记录
                self.last_connect_failure = None;
                Ok(())
            }
            Ok(Err(e)) => {
                self.healthy = false;
                let error_msg = format!("MCP 服务器 '{}' 重连失败: {}", self.server_name, e);
                // 记录失败，启动冷却期
                self.last_connect_failure = Some(ConnectFailureRecord {
                    at: std::time::Instant::now(),
                    error: error_msg.clone(),
                });
                Err(crate::error::ToolError::Internal(error_msg))
            }
            Err(_) => {
                self.healthy = false;
                let error_msg = format!(
                    "MCP 服务器 '{}' 重连超时（{}秒）",
                    self.server_name, RECONNECT_TIMEOUT_SECS
                );
                // 记录失败，启动冷却期
                self.last_connect_failure = Some(ConnectFailureRecord {
                    at: std::time::Instant::now(),
                    error: error_msg.clone(),
                });
                Err(crate::error::ToolError::Internal(error_msg))
            }
        }
    }

    /// 清除连接失败记录（成功路径）
    ///
    /// watchdog 后台重连成功后调用，使下次 `ensure_connected` 不再被冷却期阻塞。
    pub fn clear_connect_failure(&mut self) {
        if self.last_connect_failure.is_some() {
            tracing::debug!(
                "MCP 服务器 [{}] 连接失败记录已清除（watchdog 重连成功）",
                self.server_name
            );
            self.last_connect_failure = None;
        }
    }

    /// 调用工具（支持外部 CancellationToken）
    ///
    /// M6 加固：与 call_tool 平行的新接口，允许调用方传入外部取消令牌。
    /// - Stdio 传输：在 select! 中同时监听 internal token 和 external token，
    ///   external 触发时发送 `notifications/cancelled` 通知
    /// - HTTP 传输：当前不支持请求级取消，external_cancel 被忽略（仍走原 call_tool）
    pub async fn call_tool_with_cancel(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
        external_cancel: Option<&CancellationToken>,
    ) -> ToolResult<ToolExecutionResult> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => {
                client
                    .call_tool_with_cancel(name, arguments, external_cancel)
                    .await
            }
            McpClientInner::Http(client) => {
                // HTTP 传输暂不支持请求级取消；保持原行为
                let _ = external_cancel;
                client.call_tool(name, arguments).await
            }
        }
    }

    /// 列出 MCP 服务器提供的资源（支持 cursor 分页）
    pub async fn list_resources_page(&mut self, cursor: Option<&str>) -> ToolResult<ResourcePage> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.list_resources_page(cursor).await,
            McpClientInner::Http(client) => client.list_resources_page(cursor).await,
        }
    }

    /// 列出 MCP 资源模板（支持 cursor 分页）
    pub async fn list_resource_templates_page(
        &mut self,
        cursor: Option<&str>,
    ) -> ToolResult<ResourceTemplatePage> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.list_resource_templates_page(cursor).await,
            McpClientInner::Http(client) => client.list_resource_templates_page(cursor).await,
        }
    }

    /// 读取 MCP 资源
    pub async fn read_resource(&mut self, uri: &str) -> ToolResult<Vec<ResourceContent>> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.read_resource(uri).await,
            McpClientInner::Http(client) => client.read_resource(uri).await,
        }
    }

    /// 列出 MCP 服务器提供的提示词模板
    pub async fn list_prompts(&mut self) -> ToolResult<Vec<PromptInfo>> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.list_prompts().await,
            McpClientInner::Http(client) => client.list_prompts().await,
        }
    }

    /// 获取 MCP 提示词模板
    pub async fn get_prompt(
        &mut self,
        name: &str,
        arguments: Option<serde_json::Value>,
    ) -> ToolResult<PromptResult> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.get_prompt(name, arguments).await,
            McpClientInner::Http(client) => client.get_prompt(name, arguments).await,
        }
    }

    /// 取消指定 ID 的待处理请求
    ///
    /// 当前仅 stdio 传输支持取消；HTTP 传输会返回 `RequestNotFound`。
    pub async fn cancel_request(&self, id: u64) -> ToolResult<()> {
        match &self.inner {
            McpClientInner::Stdio(client) => client.cancel_request(id).await,
            McpClientInner::Http(_) => Err(ToolError::RequestNotFound(id.to_string())),
        }
    }

    /// 获取传输类型
    ///
    /// 返回 "stdio" 或 "http"，用于健康检查和状态展示。
    pub fn transport_type(&self) -> &'static str {
        match self.inner {
            McpClientInner::Stdio(_) => "stdio",
            McpClientInner::Http(_) => "http",
        }
    }

    /// 设置服务器日志级别
    ///
    /// 调用 `logging/setLogLevel` 请求，让服务器按指定级别发送 `notifications/message` 通知。
    pub async fn set_log_level(&mut self, level: &str) -> ToolResult<()> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => client.set_log_level(level).await,
            McpClientInner::Http(client) => client.set_log_level(level).await,
        }
    }

    /// 设置进度通知发送端（仅 stdio 传输支持）
    ///
    /// 设置后，服务器发送的 `notifications/progress` 将通过此通道转发给前端。
    /// HTTP 传输当前不支持进度通知转发。
    pub fn set_progress_sender(
        &mut self,
        tx: mpsc::UnboundedSender<ProgressNotification>,
    ) -> ToolResult<()> {
        match &mut self.inner {
            McpClientInner::Stdio(client) => {
                client.set_progress_sender(tx);
                Ok(())
            }
            McpClientInner::Http(_) => {
                tracing::warn!("HTTP 传输不支持进度通知转发");
                Ok(())
            }
        }
    }
}

// =============================================================================
// 后台健康监控 watchdog
// =============================================================================

/// 启动 MCP 客户端后台健康监控 watchdog
///
/// 定期对 MCP 客户端执行 `health_check()`，自动重连已死亡的 stdio 服务器。
/// 健康检查失败后客户端被标记为不健康，executor 可通过 `is_healthy()` 跳过不可用服务器。
///
/// # 参数
/// - `client`: 共享的 MCP 客户端（Arc<Mutex<McpClient>>）
/// - `interval`: 检查间隔（推荐 60s，过短会增加系统负担）
/// - `cancellation_token`: 取消令牌，用于优雅停止 watchdog
///
/// # 返回
/// watchdog 任务的 JoinHandle，可用于等待任务结束
///
/// # retry-after 抑制
///
/// 当重连失败时，记录失败时间并在 `MCP_RECONNECT_SUPPRESSION_SECS` 内
/// 跳过重连尝试，避免短时间内反复重连已死亡的服务器（"MCP: Skipping
/// reconnect to '{}' for {}s after recent failure"）。
pub fn spawn_mcp_health_watchdog(
    client: SharedMcpClient,
    interval: std::time::Duration,
    cancellation_token: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        // 记录上次重连失败时间
        // 在抑制窗口内跳过重连
        let mut last_reconnect_failure: Option<std::time::Instant> = None;
        const MCP_RECONNECT_SUPPRESSION_SECS: u64 = 30;
        // 跳过第一次立即触发（启动时刚 initialize 过，无需立即检查）
        ticker.tick().await;

        loop {
            tokio::select! {
                biased;
                _ = cancellation_token.cancelled() => {
                    tracing::debug!("MCP 健康 watchdog 已停止");
                    break;
                }
                _ = ticker.tick() => {
                    // 第一步：短暂持锁，仅做轻量 is_alive 检查
                    let needs_reconnect = {
                        let mut guard = match client.try_lock() {
                            Ok(g) => g,
                            Err(_) => {
                                tracing::trace!(
                                    "MCP 客户端正忙，跳过本次健康检查"
                                );
                                continue;
                            }
                        };
                        !guard.is_alive()
                    };

                    if !needs_reconnect {
                        // 进程存活。对 stdio 客户端，is_alive() 是真实进程检查，
                        // 可信任 → 恢复 healthy=true。
                        // 对 HTTP 客户端，is_alive() 总是返回 true（无状态连接），
                        // 不能据此判定实际可用性 → 不修改 healthy 字段，
                        // 避免覆盖外部组件（如 GUI 超时检查）主动 mark_unhealthy 的结果。
                        let mut guard = match client.try_lock() {
                            Ok(g) => g,
                            Err(_) => continue,
                        };
                        // 仅当进程存活但被标记为不健康时，对 stdio 客户端恢复 healthy。
                        // 通过尝试 trigger_recover_health 区分：stdio 客户端可恢复，
                        // HTTP 客户端保持原状（healthy 字段不变）。
                        if !guard.is_healthy() {
                            if guard.try_recover_health() {
                                tracing::info!(
                                    "MCP 健康 watchdog：stdio 服务器进程存活，恢复 healthy=true"
                                );
                            } else {
                                tracing::debug!(
                                    "MCP 健康 watchdog：HTTP 服务器仍标记为不健康（等待实际调用验证）"
                                );
                            }
                        }
                        drop(guard);
                        continue;
                    }

                    // 第二步：需要重连，执行完整的 health_check（含指数退避）
                    // 此时锁会被 health_check 内部的 stop/start 占用较长时间，
                    // 但这是必要的：重连期间必须独占客户端

                    // 检查是否在抑制窗口内
                    if let Some(failure_time) = last_reconnect_failure {
                        let elapsed = failure_time.elapsed();
                        let suppression = std::time::Duration::from_secs(MCP_RECONNECT_SUPPRESSION_SECS);
                        if elapsed < suppression {
                            let remaining = suppression - elapsed;
                            let server_name = {
                                let guard = match client.try_lock() {
                                    Ok(g) => g,
                                    Err(_) => continue,
                                };
                                guard.server_name().to_string()
                            };
                            tracing::debug!(
                                "MCP: 跳过 '{}' 的重连（上次失败 {}s 前，抑制窗口剩余 {}s）",
                                server_name,
                                elapsed.as_secs(),
                                remaining.as_secs()
                            );
                            continue;
                        }
                    }

                    tracing::warn!(
                        "MCP 健康 watchdog：检测到服务器已死，开始重连"
                    );
                    let healthy = {
                        let mut guard = match client.try_lock() {
                            Ok(g) => g,
                            Err(_) => {
                                tracing::trace!(
                                    "MCP 客户端正忙，重连推迟到下次检查"
                                );
                                continue;
                            }
                        };
                        guard.health_check().await
                    };

                    if !healthy {
                        tracing::warn!(
                            "MCP 健康 watchdog：重连失败，服务器标记为不健康"
                        );
                        // 记录失败时间，启动抑制窗口
                        last_reconnect_failure = Some(std::time::Instant::now());
                    } else {
                        tracing::info!(
                            "MCP 健康 watchdog：重连成功"
                        );
                        // 重连成功，清除失败记录
                        last_reconnect_failure = None;
                        // 成功路径：
                        // 清除 ensure_connected 的失败冷却记录，
                        // 使下次工具调用不再被冷却期阻塞
                        if let Ok(mut guard) = client.try_lock() {
                            guard.clear_connect_failure();
                        }
                    }
                }
            }
        }
    })
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 从 MCP tools/call 结果中提取模型可见文本
///
/// 标准格式: `{ content: [{ type: "text", text: "..." }] }`。
/// 非文本项（图片/音频/二进制资源）一律降级为占位说明：此前图片项直接被丢弃，
/// 而只有图片时回退 `result.to_string()` 会把整段 base64 塞进模型上下文，
/// 单条可达数十万字符并直接触发压缩。
fn extract_tool_result_text(result: &serde_json::Value) -> String {
    const EMPTY_TEXT: &str = "(MCP 工具执行完成，未返回文本内容)";

    let Some(content) = result.get("content").and_then(|c| c.as_array()) else {
        // 非标准结果（无 content 数组）：保留原始 JSON，便于模型与用户排查
        return result.to_string();
    };
    if content.is_empty() {
        return EMPTY_TEXT.to_string();
    }

    let mut parts: Vec<String> = Vec::new();
    for item in content {
        let ty = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let mime = item
            .get("mimeType")
            .or_else(|| item.get("mime_type"))
            .and_then(|v| v.as_str())
            .unwrap_or("未知类型");
        match ty {
            "text" => {
                if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        parts.push(text.to_string());
                    }
                }
            }
            "image" | "audio" => {
                let kind = if ty == "image" { "图片" } else { "音频" };
                parts.push(omitted_media_note(kind, mime, item.get("data")));
            }
            "resource" => {
                let res = item.get("resource").unwrap_or(item);
                let uri = res.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                let res_mime = res
                    .get("mimeType")
                    .or_else(|| res.get("mime_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(mime);
                if let Some(text) = res.get("text").and_then(|v| v.as_str()) {
                    parts.push(text.to_string());
                } else if res.get("blob").is_some() {
                    let note = omitted_media_note("资源内容", res_mime, res.get("blob"));
                    parts.push(if uri.is_empty() {
                        note
                    } else {
                        format!("{note} uri={uri}")
                    });
                } else if !uri.is_empty() {
                    parts.push(format!("[资源] {uri}"));
                }
            }
            "resource_link" => {
                if let Some(uri) = item.get("uri").and_then(|v| v.as_str()) {
                    parts.push(format!("[资源链接] {uri}"));
                }
            }
            other => parts.push(format!("[{other} 内容已省略]")),
        }
    }

    if parts.is_empty() {
        EMPTY_TEXT.to_string()
    } else {
        parts.join("\n")
    }
}

/// 生成“非文本内容已省略”的占位说明（含估算体积，避免把 base64 塞进上下文）
fn omitted_media_note(kind: &str, mime: &str, data: Option<&serde_json::Value>) -> String {
    let bytes = data
        .and_then(|v| v.as_str())
        .map(base64_decoded_len)
        .unwrap_or(0);
    if bytes == 0 {
        format!("[{kind}已省略：{mime}]")
    } else {
        format!("[{kind}已省略：{mime}，约 {}]", human_size(bytes))
    }
}

/// 估算 base64 字符串解码后的字节数
fn base64_decoded_len(data: &str) -> usize {
    let pad = data.bytes().rev().take(2).filter(|b| *b == b'=').count();
    (data.len() / 4).saturating_mul(3).saturating_sub(pad)
}

fn human_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let f = bytes as f64;
    if f >= MB {
        format!("{:.1} MB", f / MB)
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{bytes} 字节")
    }
}

// =============================================================================
// MCP Schema 磁盘缓存
// =============================================================================
// 缓存 MCP 工具定义到磁盘，加速启动并避免 prompt cache miss。
// 当 MCP 服务器不可用或超时时，回退到磁盘缓存。
// 缓存有效期：MCP_SCHEMA_CACHE_MAX_AGE_HOURS = 24 小时
// =============================================================================

/// MCP schema 缓存的最大年龄（小时）
const MCP_SCHEMA_CACHE_MAX_AGE_HOURS: i64 = 24;

/// 单个 MCP 服务器的缓存 schema
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedMcpSchema {
    /// 工具列表
    pub tools: Vec<McpTool>,
    /// 缓存时间（RFC3339）
    pub cached_at: String,
    /// 服务器配置指纹
    ///
    /// 对 command + args + env 计算确定性 hash。
    /// 配置变更 → 指纹变 → 缓存自动失效，无需 TTL。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_fingerprint: Option<u64>,
}

/// MCP schema 磁盘缓存
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSchemaCache {
    /// 缓存格式版本
    pub version: u32,
    /// 所有服务器的缓存 schema（key = server_name）
    pub schemas: HashMap<String, CachedMcpSchema>,
}

impl Default for McpSchemaCache {
    fn default() -> Self {
        Self {
            version: 1,
            schemas: HashMap::new(),
        }
    }
}

impl McpSchemaCache {
    /// 获取缓存文件路径
    ///
    /// 默认路径：`~/.sinocode/mcp-schema-cache.json`
    /// 可通过 `SINOCODE_HOME` 环境变量覆盖根目录。
    fn cache_path() -> Option<std::path::PathBuf> {
        if let Ok(custom_home) = std::env::var("SINOCODE_HOME") {
            if !custom_home.is_empty() {
                return Some(std::path::PathBuf::from(custom_home).join("mcp-schema-cache.json"));
            }
        }
        let home = dirs::home_dir()?;
        Some(home.join(".sinocode").join("mcp-schema-cache.json"))
    }

    /// 从磁盘加载缓存
    ///
    /// 若文件不存在、解析失败则返回空缓存。
    pub fn load() -> Self {
        let path = match Self::cache_path() {
            Some(p) => p,
            None => return Self::default(),
        };
        match std::fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<Self>(&content) {
                Ok(cache) => cache,
                Err(e) => {
                    tracing::warn!("解析 MCP schema 缓存失败（使用空缓存）: {}", e);
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    /// 保存缓存到磁盘（原子写入）
    pub fn save(&self) {
        let path = match Self::cache_path() {
            Some(p) => p,
            None => return,
        };
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    tracing::debug!("创建 MCP schema 缓存目录失败: {}", e);
                    return;
                }
            }
        }
        match serde_json::to_string_pretty(self) {
            Ok(content) => {
                let tmp_path = path.with_extension("json.tmp");
                // BUG-051 修复：用 File + sync_all 替代 std::fs::write，
                // 确保数据落盘后再 rename，与 checkpoint.rs/session_store/ 保持一致。
                let write_ok = {
                    let mut file = match std::fs::File::create(&tmp_path) {
                        Ok(f) => f,
                        Err(e) => {
                            tracing::warn!("创建 MCP schema 缓存临时文件失败: {}", e);
                            return;
                        }
                    };
                    use std::io::Write;
                    if let Err(e) = file.write_all(content.as_bytes()) {
                        tracing::warn!("写入 MCP schema 缓存失败: {}", e);
                        let _ = std::fs::remove_file(&tmp_path);
                        return;
                    }
                    // 关键：fsync 确保数据落盘后再 rename
                    if let Err(e) = file.sync_all() {
                        tracing::warn!("sync_all MCP schema 缓存失败: {}", e);
                        let _ = std::fs::remove_file(&tmp_path);
                        return;
                    }
                    true
                };
                if !write_ok {
                    return;
                }
                if std::fs::rename(&tmp_path, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp_path);
                    return;
                }
                tracing::debug!("MCP schema 缓存已保存: {:?}", path);
            }
            Err(e) => {
                tracing::warn!("序列化 MCP schema 缓存失败: {}", e);
            }
        }
    }

    /// 获取指定服务器的缓存工具列表（若未过期且指纹匹配）
    ///
    /// 返回 `Some(Vec<McpTool>)` 表示缓存有效，`None` 表示无缓存、已过期或指纹不匹配。
    ///
    /// 若提供了 `expected_fingerprint`
    /// 则校验缓存中的指纹是否匹配。配置变更 → 指纹变 → 缓存自动失效。
    pub fn get(&self, server_name: &str) -> Option<Vec<McpTool>> {
        let cached = self.schemas.get(server_name)?;
        // 检查缓存年龄
        if let Ok(cached_at) = chrono::DateTime::parse_from_rfc3339(&cached.cached_at) {
            let age =
                chrono::Utc::now().signed_duration_since(cached_at.with_timezone(&chrono::Utc));
            if age.num_hours() > MCP_SCHEMA_CACHE_MAX_AGE_HOURS {
                tracing::debug!(
                    "MCP schema 缓存已过期（server={}, {}h > {}h）",
                    server_name,
                    age.num_hours(),
                    MCP_SCHEMA_CACHE_MAX_AGE_HOURS
                );
                return None;
            }
        }
        Some(cached.tools.clone())
    }

    /// 带指纹校验的获取
    ///
    /// 若缓存的 config_fingerprint 与 expected_fingerprint 不匹配，返回 None。
    pub fn get_with_fingerprint(
        &self,
        server_name: &str,
        expected_fingerprint: u64,
    ) -> Option<Vec<McpTool>> {
        let cached = self.schemas.get(server_name)?;
        // 指纹校验：配置变更 → 指纹变 → 缓存失效
        if cached.config_fingerprint != Some(expected_fingerprint) {
            tracing::debug!(
                "MCP schema 缓存指纹不匹配（server={}, expected={}, actual={:?}）",
                server_name,
                expected_fingerprint,
                cached.config_fingerprint
            );
            return None;
        }
        // 同时检查 TTL（双保险）
        if let Ok(cached_at) = chrono::DateTime::parse_from_rfc3339(&cached.cached_at) {
            let age =
                chrono::Utc::now().signed_duration_since(cached_at.with_timezone(&chrono::Utc));
            if age.num_hours() > MCP_SCHEMA_CACHE_MAX_AGE_HOURS {
                return None;
            }
        }
        Some(cached.tools.clone())
    }

    /// 更新指定服务器的缓存
    pub fn set(&mut self, server_name: &str, tools: Vec<McpTool>) {
        self.schemas.insert(
            server_name.to_string(),
            CachedMcpSchema {
                tools,
                cached_at: chrono::Utc::now().to_rfc3339(),
                config_fingerprint: None,
            },
        );
    }

    /// 带指纹的更新
    ///
    /// 返回 true 表示指纹变化（实际更新），false 表示指纹相同（无需重写）。
    pub fn set_with_fingerprint(
        &mut self,
        server_name: &str,
        tools: Vec<McpTool>,
        fingerprint: u64,
    ) -> bool {
        let existing = self.schemas.get(server_name);
        if let Some(cached) = existing {
            if cached.config_fingerprint == Some(fingerprint) {
                // 指纹相同，无需更新
                return false;
            }
        }
        self.schemas.insert(
            server_name.to_string(),
            CachedMcpSchema {
                tools,
                cached_at: chrono::Utc::now().to_rfc3339(),
                config_fingerprint: Some(fingerprint),
            },
        );
        true
    }

    /// 计算服务器配置的指纹
    ///
    /// 对 command + args + env 计算确定性 hash：
    /// - env 字段排序后 hash（避免顺序差异）
    /// - args 用分隔符连接（避免 `["a","b"]` 与 `["ab"]` 同 hash）
    pub fn fingerprint_config(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();

        // command
        command.hash(&mut hasher);
        // args 用分隔符连接，避免 ["a","b"] 与 ["ab"] 同 hash
        hasher.write_u8(0xFF); // 分隔符
        args.iter().for_each(|a| {
            a.hash(&mut hasher);
            hasher.write_u8(0x00); // 参数边界
        });

        // env 排序后 hash
        hasher.write_u8(0xFE); // 分隔符
        let mut env_keys: Vec<&String> = env.keys().collect();
        env_keys.sort();
        for key in env_keys {
            key.hash(&mut hasher);
            hasher.write_u8(0x01); // kv 分隔
            env.get(key).unwrap().hash(&mut hasher);
        }

        hasher.finish()
    }

    /// 移除指定服务器的缓存
    pub fn remove(&mut self, server_name: &str) {
        self.schemas.remove(server_name);
    }

    /// 清空所有缓存
    pub fn clear(&mut self) {
        self.schemas.clear();
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests;
