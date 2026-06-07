// =============================================================================
// CnCoder Plugins - 错误类型定义
// =============================================================================

use std::path::PathBuf;

/// 插件系统错误类型
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// IO 错误（文件读取/写入）
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    /// JSON 解析错误
    #[error("JSON 解析错误: {0}")]
    Json(#[from] serde_json::Error),

    /// YAML 解析错误
    #[error("YAML 解析错误: {0}")]
    Yaml(#[from] serde_yaml::Error),

    /// 插件目录不存在
    #[error("插件目录不存在: {0}")]
    DirectoryNotFound(PathBuf),

    /// 插件配置无效
    #[error("插件配置无效: {message} (路径: {path:?})")]
    InvalidConfig {
        message: String,
        path: PathBuf,
    },

    /// Skill 解析失败
    #[error("Skill 解析失败: {name} - {reason}")]
    SkillParseFailed { name: String, reason: String },

    /// Hook 解析失败
    #[error("Hook 解析失败: {reason}")]
    HookParseFailed { reason: String },

    /// 命令解析失败
    #[error("命令解析失败: {name} - {reason}")]
    CommandParseFailed { name: String, reason: String },

    /// 通用错误
    #[error("{0}")]
    Other(String),
}

/// 插件系统结果类型
pub type PluginResult<T> = Result<T, PluginError>;
