// =============================================================================
// SinoCode Server - 请求/响应类型定义
// =============================================================================
// 定义 REST API 的请求体和响应体 JSON 结构。
// =============================================================================

use serde::{Deserialize, Serialize};
use sinocode_core::SessionStatus;
use sinocode_models::types::ChatMessage;

// =============================================================================
// 会话相关类型
// =============================================================================

/// 创建会话请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    /// 会话标题（可选）
    pub title: Option<String>,
    /// 项目根目录（可选）
    pub root_path: Option<String>,
    /// 是否 Plan Mode
    #[serde(default)]
    pub plan_mode: bool,
}

/// 会话信息响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: String,
    /// 最后更新时间
    pub updated_at: String,
    /// 当前状态
    pub status: SessionStatus,
    /// 消息数量
    pub message_count: usize,
    /// 使用的模型名称
    pub model: String,
}

/// 会话详情响应（包含配置信息）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetail {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: String,
    /// 最后更新时间
    pub updated_at: String,
    /// 当前状态
    pub status: SessionStatus,
    /// 消息数量
    pub message_count: usize,
    /// 使用的模型名称
    pub model: String,
    /// 是否 Plan Mode
    pub plan_mode: bool,
    /// 项目根目录
    pub root_path: Option<String>,
    /// 会话已有消息的估算 Token 占用（用于打开软件时初始化 Ctx 进度，避免恒为 0%）
    pub token_count: usize,
}

// =============================================================================
// 对话相关类型
// =============================================================================

/// 发送消息请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    /// 用户消息
    pub message: String,
    /// 指定模型（可选，覆盖默认路由）
    pub model: Option<String>,
}

/// 对话消息响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessageInfo {
    /// 消息角色
    pub role: String,
    /// 消息内容
    pub content: String,
    /// 工具调用（仅 assistant 角色）
    pub tool_calls: Option<Vec<serde_json::Value>>,
}

impl From<&ChatMessage> for ChatMessageInfo {
    fn from(msg: &ChatMessage) -> Self {
        Self {
            role: msg.role.clone(),
            content: msg.content.as_text(),
            tool_calls: msg.tool_calls.as_ref().map(|tcs| {
                tcs.iter()
                    .map(|tc| {
                        serde_json::json!({
                            "id": tc.id,
                            "type": tc.call_type,
                            "function": {
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                            }
                        })
                    })
                    .collect()
            }),
        }
    }
}

/// SSE 流式事件
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SseEvent {
    /// 流式文本 Token
    #[serde(rename = "token")]
    Token { content: String },
    /// 工具调用开始
    #[serde(rename = "tool_call")]
    ToolCall {
        call_id: String,
        tool_name: String,
        arguments: String,
    },
    /// 工具执行结果
    #[serde(rename = "tool_result")]
    ToolResult {
        call_id: String,
        tool_name: String,
        success: bool,
        content: String,
    },
    /// Agent 完成
    #[serde(rename = "done")]
    Done { output: String },
    /// 错误
    #[serde(rename = "error")]
    Error { message: String },
    /// 命令输出流式事件
    #[serde(rename = "command_output")]
    CommandOutput {
        /// 输出类型：stdout 或 stderr
        stream_type: String,
        /// 输出行内容
        line: String,
    },
}

// =============================================================================
// 配置相关类型
// =============================================================================

/// 配置更新请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfigRequest {
    /// 默认提供商（可选）
    pub default_provider: Option<String>,
    /// 默认模型（可选）
    pub default_model: Option<String>,
    /// 上下文窗口大小（可选）
    pub context_window: Option<usize>,
    /// 项目根目录（可选）
    pub project_root: Option<String>,
    /// 是否启用网络访问（可选）
    pub network_enabled: Option<bool>,
    /// 是否严格模式（可选）
    pub strict_mode: Option<bool>,
}

// =============================================================================
// 工具相关类型
// =============================================================================

/// 工具信息响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInfo {
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 工具分类
    pub category: String,
    /// 风险等级
    pub risk_level: String,
    /// 参数 Schema
    pub parameters: serde_json::Value,
    /// 是否需要审批
    pub requires_approval: bool,
}

/// 执行工具请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteToolRequest {
    /// 工具参数（JSON 对象）
    pub arguments: serde_json::Value,
}

/// 执行工具响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteToolResponse {
    /// 是否成功
    pub success: bool,
    /// 结果内容
    pub content: Option<String>,
    /// 错误信息
    pub error: Option<String>,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
}

// =============================================================================
// 文件操作相关类型
// =============================================================================

/// 文件树请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTreeRequest {
    /// 根目录路径
    pub path: String,
    /// 递归深度（可选，默认 3）
    pub depth: Option<usize>,
}

/// 文件树节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTreeNode {
    /// 文件/目录名称
    pub name: String,
    /// 完整路径
    pub path: String,
    /// 是否为目录
    pub is_dir: bool,
    /// 子节点（仅目录有）
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<FileTreeNode>,
}

/// 读取文件响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFileResponse {
    /// 文件路径
    pub path: String,
    /// 文件内容
    pub content: String,
}

/// 写入文件请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteFileRequest {
    /// 文件路径
    pub path: String,
    /// 文件内容
    pub content: String,
}

/// 编辑文件请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditFileRequest {
    /// 文件路径
    pub path: String,
    /// 要替换的旧内容
    pub old_str: String,
    /// 替换后的新内容
    pub new_str: String,
}

// =============================================================================
// 模型相关类型
// =============================================================================

/// 模型信息响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    /// 提供商名称
    pub provider: String,
    /// 提供商类型
    pub provider_type: String,
    /// 默认模型
    pub default_model: String,
    /// 可用模型列表
    pub available_models: Vec<String>,
}

/// 切换模型请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchModelRequest {
    /// 提供商名称（可选）
    pub provider: Option<String>,
    /// 模型名称
    pub model: String,
}

/// P1-1：刷新动态模型目录请求
///
/// `POST /api/models/refresh`
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RefreshModelsRequest {
    /// 只刷新指定提供商；缺省/None 表示刷新全部已注册提供商
    #[serde(default)]
    pub provider: Option<String>,
    /// 是否绕过 TTL 强制拉取 provider 端点
    #[serde(default)]
    pub force: bool,
}

// =============================================================================
// P1-3：协议 v1 顶层已知字段注册表
// =============================================================================
// 仅对【请求】DTO 注册（响应 DTO 不加严，避免输出契约自缚）。
// legacy 客户端始终宽松；协商为 v1 的客户端在 NegotiatedJson 提取器中据此拒绝
// 顶层未知字段。嵌套对象的未知字段 v1 不拒绝。
crate::impl_known_fields!(CreateSessionRequest, ["title", "root_path", "plan_mode"]);
crate::impl_known_fields!(ChatRequest, ["message", "model"]);
crate::impl_known_fields!(
    UpdateConfigRequest,
    [
        "default_provider",
        "default_model",
        "context_window",
        "project_root",
        "network_enabled",
        "strict_mode"
    ]
);
crate::impl_known_fields!(ExecuteToolRequest, ["arguments"]);
crate::impl_known_fields!(FileTreeRequest, ["path", "depth"]);
crate::impl_known_fields!(WriteFileRequest, ["path", "content"]);
crate::impl_known_fields!(EditFileRequest, ["path", "old_str", "new_str"]);
crate::impl_known_fields!(SwitchModelRequest, ["provider", "model"]);
crate::impl_known_fields!(RefreshModelsRequest, ["provider", "force"]);
