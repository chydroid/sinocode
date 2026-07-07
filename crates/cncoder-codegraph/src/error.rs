//! CodeGraph 错误类型

use thiserror::Error;

/// CodeGraph 操作错误
#[derive(Debug, Error)]
pub enum CodeGraphError {
    #[error("数据库错误: {0}")]
    DatabaseError(String),

    #[error("解析错误: {0}")]
    ParseError(String),

    #[error("不支持的语言: {0}")]
    UnsupportedLanguage(String),

    #[error("节点未找到: {0}")]
    NodeNotFound(String),

    #[error("文件未找到: {0}")]
    FileNotFound(String),

    #[error("IO 错误: {0}")]
    IoError(#[from] std::io::Error),

    #[error("SQLite 错误: {0}")]
    SqliteError(#[from] rusqlite::Error),

    #[error("序列化错误: {0}")]
    SerdeError(#[from] serde_json::Error),

    #[error("Tree-sitter 语言设置失败: {0}")]
    LanguageError(String),

    #[error("项目未初始化: {0}")]
    NotInitialized(String),
}

pub type CodeGraphResult<T> = Result<T, CodeGraphError>;
