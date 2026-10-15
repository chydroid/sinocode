// =============================================================================
// SinoCode Server - 统一错误处理
// =============================================================================
// 定义 API 层的统一错误类型和响应格式。
// =============================================================================

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// 统一 API 错误响应
#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    /// 错误代码（如 "SESSION_NOT_FOUND"）
    pub code: String,
    /// 错误描述
    pub message: String,
}

impl ApiError {
    /// 创建新的 API 错误
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    // ── 会话相关错误 ──

    /// 会话不存在
    pub fn session_not_found(id: &str) -> Self {
        Self::new("SESSION_NOT_FOUND", format!("会话不存在: {}", id))
    }

    /// 会话创建失败
    pub fn session_create_failed(msg: impl Into<String>) -> Self {
        Self::new("SESSION_CREATE_FAILED", msg)
    }

    // ── 配置相关错误 ──

    /// 配置加载失败
    pub fn config_load_failed(msg: impl Into<String>) -> Self {
        Self::new("CONFIG_LOAD_FAILED", msg)
    }

    /// 配置保存失败
    pub fn config_save_failed(msg: impl Into<String>) -> Self {
        Self::new("CONFIG_SAVE_FAILED", msg)
    }

    /// 配置已存在
    pub fn config_already_exists() -> Self {
        Self::new("CONFIG_ALREADY_EXISTS", "配置文件已存在")
    }

    // ── 模型相关错误 ──

    /// 没有可用的模型提供商
    pub fn no_provider() -> Self {
        Self::new("NO_PROVIDER", "没有可用的模型提供商")
    }

    /// 模型切换失败
    pub fn model_switch_failed(msg: impl Into<String>) -> Self {
        Self::new("MODEL_SWITCH_FAILED", msg)
    }

    /// 模型名称无效
    pub fn invalid_model(msg: impl Into<String>) -> Self {
        Self::new("INVALID_MODEL", msg)
    }

    /// 提供商无效或未注册
    pub fn invalid_provider(msg: impl Into<String>) -> Self {
        Self::new("INVALID_PROVIDER", msg)
    }

    // ── 工具相关错误 ──

    /// 工具不存在
    pub fn tool_not_found(name: &str) -> Self {
        Self::new("TOOL_NOT_FOUND", format!("工具不存在: {}", name))
    }

    /// 工具执行失败
    pub fn tool_execution_failed(msg: impl Into<String>) -> Self {
        Self::new("TOOL_EXECUTION_FAILED", msg)
    }

    // ── 文件相关错误 ──

    /// 文件不存在
    pub fn file_not_found(path: &str) -> Self {
        Self::new("FILE_NOT_FOUND", format!("文件不存在: {}", path))
    }

    /// 文件读取失败
    pub fn file_read_failed(msg: impl Into<String>) -> Self {
        Self::new("FILE_READ_FAILED", msg)
    }

    /// 文件写入失败
    pub fn file_write_failed(msg: impl Into<String>) -> Self {
        Self::new("FILE_WRITE_FAILED", msg)
    }

    // ── 通用错误 ──

    /// 请求参数无效
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new("BAD_REQUEST", msg)
    }

    /// 权限不足
    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new("FORBIDDEN", msg)
    }

    /// 内部错误
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new("INTERNAL_ERROR", msg)
    }

    /// 对话失败
    pub fn chat_failed(msg: impl Into<String>) -> Self {
        Self::new("CHAT_FAILED", msg)
    }
}

/// 将 ApiError 转换为 Axum HTTP 响应
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.code.as_str() {
            "SESSION_NOT_FOUND" | "FILE_NOT_FOUND" | "TOOL_NOT_FOUND" => StatusCode::NOT_FOUND,
            "BAD_REQUEST" | "CONFIG_ALREADY_EXISTS" => StatusCode::BAD_REQUEST,
            "FORBIDDEN" => StatusCode::FORBIDDEN,
            "INTERNAL_ERROR"
            | "CHAT_FAILED"
            | "CONFIG_LOAD_FAILED"
            | "CONFIG_SAVE_FAILED"
            | "SESSION_CREATE_FAILED"
            | "TOOL_EXECUTION_FAILED"
            | "FILE_READ_FAILED"
            | "FILE_WRITE_FAILED"
            | "MODEL_SWITCH_FAILED"
            | "NO_PROVIDER" => StatusCode::INTERNAL_SERVER_ERROR,
            "INVALID_MODEL" | "INVALID_PROVIDER" => StatusCode::BAD_REQUEST,
            "TIMEOUT" => StatusCode::REQUEST_TIMEOUT,
            "SESSION_ERROR" => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };

        (status, axum::Json(self)).into_response()
    }
}

/// 从核心错误转换为 API 错误
///
/// 尽量保留语义：沙箱错误映射为 FORBIDDEN，会话不存在映射为 SESSION_NOT_FOUND，
/// 工具不存在映射为 TOOL_NOT_FOUND，上下文/序列化错误映射为 BAD_REQUEST。
impl From<sinocode_core::CoreError> for ApiError {
    fn from(err: sinocode_core::CoreError) -> Self {
        use sinocode_core::CoreError;
        let msg = err.to_string();
        match err {
            CoreError::SandboxError(_) => ApiError::forbidden(msg),
            CoreError::SessionError(_) => {
                if msg.contains("不存在") {
                    ApiError::new("SESSION_NOT_FOUND", msg)
                } else {
                    ApiError::new("SESSION_ERROR", msg)
                }
            }
            CoreError::ToolError(_) => {
                if msg.contains("不存在") {
                    ApiError::tool_not_found(&msg)
                } else {
                    ApiError::tool_execution_failed(msg)
                }
            }
            CoreError::ContextError(_) | CoreError::SerializationError(_) => {
                ApiError::bad_request(msg)
            }
            CoreError::ModelError(_) => ApiError::chat_failed(msg),
            CoreError::TimeoutError(_) => ApiError::new("TIMEOUT", msg),
            _ => ApiError::internal(msg),
        }
    }
}

/// 从 IO 错误转换为 API 错误
impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        ApiError::internal(err.to_string())
    }
}
