// =============================================================================
// SinoCode Core - 对话导出 (Conversation Export)
// =============================================================================
// 对话导出理念，将 Agent 对话历史导出为多种格式
// 方便用户保存、分享和分析对话记录。
//
// 支持导出格式：
// - Markdown：适合阅读和分享
// - JSON：适合程序化处理
// - HTML：适合浏览器查看
// - Plain Text：适合简单文本记录
//
// 支持导出范围：
// - 单会话导出
// - 批量会话导出
// - 日期范围筛选
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info};

use sinocode_models::types::ChatMessage;

// =============================================================================
// 导出格式
// =============================================================================

/// 导出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Markdown 格式（推荐）
    #[default]
    Markdown,
    /// JSON 格式（完整数据）
    Json,
    /// HTML 格式（浏览器查看）
    Html,
    /// 纯文本格式
    PlainText,
}

impl ExportFormat {
    /// 获取文件扩展名
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
            Self::Html => "html",
            Self::PlainText => "txt",
        }
    }

    /// 获取 MIME 类型
    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown",
            Self::Json => "application/json",
            Self::Html => "text/html",
            Self::PlainText => "text/plain",
        }
    }
}

// =============================================================================
// 导出配置
// =============================================================================

/// 导出配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportConfig {
    /// 导出格式
    pub format: ExportFormat,
    /// 是否包含元数据（标题、时间、模型等）
    #[serde(default = "default_true")]
    pub include_metadata: bool,
    /// 是否包含工具调用详情
    #[serde(default = "default_true")]
    pub include_tool_calls: bool,
    /// 是否包含工具结果
    #[serde(default = "default_true")]
    pub include_tool_results: bool,
    /// 是否包含系统消息
    #[serde(default)]
    pub include_system_messages: bool,
    /// 输出目录
    pub output_dir: Option<PathBuf>,
    /// 文件名前缀（不含扩展名）
    pub filename_prefix: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            include_metadata: true,
            include_tool_calls: true,
            include_tool_results: true,
            include_system_messages: false,
            output_dir: None,
            filename_prefix: None,
        }
    }
}

// =============================================================================
// 导出结果
// =============================================================================

/// 导出结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    /// 输出文件路径
    pub file_path: PathBuf,
    /// 导出格式
    pub format: ExportFormat,
    /// 导出的消息数量
    pub message_count: usize,
    /// 文件大小（字节）
    pub file_size: u64,
    /// 导出耗时（毫秒）
    pub duration_ms: u64,
}

// =============================================================================
// 会话导出数据
// =============================================================================

/// 用于导出的会话数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportSessionData {
    /// 会话 ID
    pub session_id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 使用的模型
    pub model: Option<String>,
    /// 消息列表
    pub messages: Vec<ChatMessage>,
    /// 消息数量
    pub message_count: usize,
}

// =============================================================================
// 导出器
// =============================================================================

/// 对话导出器
///
/// 将 Agent 对话历史导出为多种格式。
pub struct ConversationExporter {
    config: ExportConfig,
}

impl ConversationExporter {
    /// 创建导出器
    pub fn new(config: ExportConfig) -> Self {
        Self { config }
    }

    /// 使用默认配置创建导出器
    pub fn default_exporter() -> Self {
        Self::new(ExportConfig::default())
    }

    /// 导出单个会话
    ///
    /// # 参数
    /// - `session`: 会话数据
    ///
    /// # 返回
    /// 导出结果
    pub fn export_session(&self, session: &ExportSessionData) -> Result<ExportResult, String> {
        let start = std::time::Instant::now();
        let content = self.render_session(session)?;
        let file_path = self.write_file(&content, &session.session_id)?;
        let file_size = content.len() as u64;
        let message_count = session.message_count;
        let duration_ms = start.elapsed().as_millis() as u64;

        info!(
            "对话导出完成: {} → {} ({} 条消息, {} 字节, {}ms)",
            session.session_id,
            file_path.display(),
            message_count,
            file_size,
            duration_ms
        );

        Ok(ExportResult {
            file_path,
            format: self.config.format,
            message_count,
            file_size,
            duration_ms,
        })
    }

    /// 批量导出多个会话
    ///
    /// # 参数
    /// - `sessions`: 会话数据列表
    ///
    /// # 返回
    /// 导出结果列表
    pub fn export_sessions(
        &self,
        sessions: &[ExportSessionData],
    ) -> Result<Vec<ExportResult>, String> {
        let mut results = Vec::with_capacity(sessions.len());
        for session in sessions {
            results.push(self.export_session(session)?);
        }
        info!("批量导出完成: {} 个会话", results.len());
        Ok(results)
    }

    /// 将多个会话合并导出为单个文件
    ///
    /// # 参数
    /// - `sessions`: 会话数据列表
    ///
    /// # 返回
    /// 导出结果
    pub fn export_sessions_merged(
        &self,
        sessions: &[ExportSessionData],
    ) -> Result<ExportResult, String> {
        let start = std::time::Instant::now();
        let mut content = String::new();
        let mut total_messages = 0usize;

        match self.config.format {
            ExportFormat::Markdown => {
                content.push_str("# SinoCode 对话历史\n\n");
                content.push_str(&format!(
                    "导出时间: {}\n\n",
                    Utc::now().format("%Y-%m-%d %H:%M:%S")
                ));
                content.push_str("---\n\n");
                for session in sessions {
                    content.push_str(&self.render_session(session)?);
                    content.push_str("\n\n---\n\n");
                    total_messages += session.message_count;
                }
            }
            ExportFormat::Json => {
                let export_data = serde_json::json!({
                    "export_time": Utc::now().to_rfc3339(),
                    "session_count": sessions.len(),
                    "sessions": sessions,
                });
                content = serde_json::to_string_pretty(&export_data)
                    .map_err(|e| format!("JSON 序列化失败: {}", e))?;
                total_messages = sessions.iter().map(|s| s.message_count).sum();
            }
            ExportFormat::Html => {
                content.push_str(HTML_HEADER);
                content.push_str(&format!(
                    "<h1>SinoCode 对话历史</h1>\n<p>导出时间: {}</p>\n",
                    Utc::now().format("%Y-%m-%d %H:%M:%S")
                ));
                for session in sessions {
                    content.push_str(&self.render_session(session)?);
                    content.push_str("<hr>\n");
                    total_messages += session.message_count;
                }
                content.push_str(HTML_FOOTER);
            }
            ExportFormat::PlainText => {
                content.push_str("SinoCode 对话历史\n");
                content.push_str(&format!(
                    "导出时间: {}\n\n",
                    Utc::now().format("%Y-%m-%d %H:%M:%S")
                ));
                for session in sessions {
                    content.push_str(&self.render_session(session)?);
                    content.push_str("\n\n---\n\n");
                    total_messages += session.message_count;
                }
            }
        }

        let session_id = "merged_sessions";
        let file_path = self.write_file(&content, session_id)?;
        let file_size = content.len() as u64;
        let duration_ms = start.elapsed().as_millis() as u64;

        Ok(ExportResult {
            file_path,
            format: self.config.format,
            message_count: total_messages,
            file_size,
            duration_ms,
        })
    }

    // =========================================================================
    // 内部方法
    // =========================================================================

    /// 渲染单个会话为对应格式的字符串
    fn render_session(&self, session: &ExportSessionData) -> Result<String, String> {
        match self.config.format {
            ExportFormat::Markdown => self.render_session_markdown(session),
            ExportFormat::Json => self.render_session_json(session),
            ExportFormat::Html => self.render_session_html(session),
            ExportFormat::PlainText => self.render_session_plaintext(session),
        }
    }

    /// 渲染为 Markdown
    fn render_session_markdown(&self, session: &ExportSessionData) -> Result<String, String> {
        let mut buf = String::new();

        // 元数据
        if self.config.include_metadata {
            let title = session.title.as_deref().unwrap_or("未命名会话");
            buf.push_str(&format!("## {}\n\n", title));
            buf.push_str(&format!("- **会话 ID**: `{}`\n", session.session_id));
            buf.push_str(&format!(
                "- **创建时间**: {}\n",
                session.created_at.format("%Y-%m-%d %H:%M:%S")
            ));
            if let Some(ref model) = session.model {
                buf.push_str(&format!("- **模型**: {}\n", model));
            }
            buf.push_str(&format!("- **消息数**: {}\n", session.message_count));
            buf.push_str("\n---\n\n");
        }

        // 消息
        for msg in &session.messages {
            match msg.role.as_str() {
                "user" => {
                    buf.push_str("### 用户\n\n");
                    buf.push_str(&self.extract_text_content(&msg.content));
                    buf.push_str("\n\n");
                }
                "assistant" => {
                    buf.push_str("### 助手\n\n");
                    buf.push_str(&self.extract_text_content(&msg.content));
                    buf.push_str("\n\n");

                    // 工具调用
                    if self.config.include_tool_calls {
                        if let Some(ref tool_calls) = msg.tool_calls {
                            for tc in tool_calls {
                                buf.push_str(&format!(
                                    "<details>\n<summary>工具调用: `{}`</summary>\n\n",
                                    tc.function.name
                                ));
                                buf.push_str("```json\n");
                                buf.push_str(&tc.function.arguments);
                                buf.push_str("\n```\n</details>\n\n");
                            }
                        }
                    }
                }
                "tool" => {
                    if self.config.include_tool_results {
                        if let Some(ref name) = msg.name {
                            buf.push_str(&format!("**工具结果** (`{}`):\n\n", name));
                        } else {
                            buf.push_str("**工具结果**:\n\n");
                        }
                        let result = self.extract_text_content(&msg.content);
                        if result.len() > 2000 {
                            buf.push_str(&format!(
                                "<details>\n<summary>结果（{} 字符，点击展开）</summary>\n\n",
                                result.len()
                            ));
                            buf.push_str(&result);
                            buf.push_str("\n</details>\n\n");
                        } else {
                            buf.push_str(&format!("```\n{}\n```\n\n", result));
                        }
                    }
                }
                "system" if self.config.include_system_messages => {
                    buf.push_str("**系统**:\n\n");
                    buf.push_str(&self.extract_text_content(&msg.content));
                    buf.push_str("\n\n");
                }
                _ => {}
            }
        }

        Ok(buf)
    }

    /// 渲染为 JSON
    fn render_session_json(&self, session: &ExportSessionData) -> Result<String, String> {
        let export_data = serde_json::json!({
            "session_id": session.session_id,
            "title": session.title,
            "created_at": session.created_at.to_rfc3339(),
            "updated_at": session.updated_at.to_rfc3339(),
            "model": session.model,
            "message_count": session.message_count,
            "messages": session.messages,
        });
        serde_json::to_string_pretty(&export_data).map_err(|e| format!("JSON 序列化失败: {}", e))
    }

    /// 渲染为 HTML
    fn render_session_html(&self, session: &ExportSessionData) -> Result<String, String> {
        let mut buf = String::new();

        let title = session.title.as_deref().unwrap_or("未命名会话");
        buf.push_str(&format!(
            "<div class=\"session\">\n<h2>{}</h2>\n",
            html_escape(title)
        ));

        if self.config.include_metadata {
            buf.push_str("<div class=\"metadata\">\n");
            buf.push_str(&format!(
                "<p><strong>会话 ID:</strong> <code>{}</code></p>\n",
                session.session_id
            ));
            buf.push_str(&format!(
                "<p><strong>创建时间:</strong> {}</p>\n",
                session.created_at.format("%Y-%m-%d %H:%M:%S")
            ));
            if let Some(ref model) = session.model {
                buf.push_str(&format!(
                    "<p><strong>模型:</strong> {}</p>\n",
                    html_escape(model)
                ));
            }
            buf.push_str(&format!(
                "<p><strong>消息数:</strong> {}</p>\n",
                session.message_count
            ));
            buf.push_str("</div>\n");
        }

        buf.push_str("<div class=\"messages\">\n");
        for msg in &session.messages {
            let role_class = msg.role.as_str();
            buf.push_str(&format!("<div class=\"message {}\">\n", role_class));

            let role_label = match msg.role.as_str() {
                "user" => "用户",
                "assistant" => "助手",
                "tool" => "工具",
                "system" => "系统",
                _ => &msg.role,
            };
            buf.push_str(&format!(
                "<div class=\"role\">{}</div>\n",
                html_escape(role_label)
            ));

            let text = self.extract_text_content(&msg.content);
            // Markdown 转 HTML（简单处理）
            let html_text = markdown_to_html(&text);
            buf.push_str(&format!("<div class=\"content\">{}</div>\n", html_text));

            if self.config.include_tool_calls {
                if let Some(ref tool_calls) = msg.tool_calls {
                    for tc in tool_calls {
                        buf.push_str(&format!(
                            "<details class=\"tool-call\">\n<summary>工具调用: <code>{}</code></summary>\n<pre><code>{}</code></pre>\n</details>\n",
                            html_escape(&tc.function.name),
                            html_escape(&tc.function.arguments),
                        ));
                    }
                }
            }

            buf.push_str("</div>\n");
        }
        buf.push_str("</div>\n</div>\n");

        Ok(buf)
    }

    /// 渲染为纯文本
    fn render_session_plaintext(&self, session: &ExportSessionData) -> Result<String, String> {
        let mut buf = String::new();

        if self.config.include_metadata {
            let title = session.title.as_deref().unwrap_or("未命名会话");
            buf.push_str(&format!("=== {} ===\n\n", title));
            buf.push_str(&format!("会话 ID: {}\n", session.session_id));
            buf.push_str(&format!(
                "创建时间: {}\n",
                session.created_at.format("%Y-%m-%d %H:%M:%S")
            ));
            if let Some(ref model) = session.model {
                buf.push_str(&format!("模型: {}\n", model));
            }
            buf.push_str(&format!("消息数: {}\n", session.message_count));
            buf.push_str("\n---\n\n");
        }

        for msg in &session.messages {
            let role_label = match msg.role.as_str() {
                "user" => "用户",
                "assistant" => "助手",
                "tool" => "工具",
                "system" => "系统",
                r => r,
            };
            buf.push_str(&format!("[{}]\n", role_label));
            buf.push_str(&self.extract_text_content(&msg.content));
            buf.push_str("\n\n");

            if self.config.include_tool_calls {
                if let Some(ref tool_calls) = msg.tool_calls {
                    for tc in tool_calls {
                        buf.push_str(&format!(
                            "  [工具调用: {}] {}\n",
                            tc.function.name, tc.function.arguments
                        ));
                    }
                }
            }
        }

        Ok(buf)
    }

    /// 从消息内容中提取文本
    fn extract_text_content(&self, content: &sinocode_models::types::MessageContent) -> String {
        match content {
            sinocode_models::types::MessageContent::Text(text) => text.clone(),
            sinocode_models::types::MessageContent::Blocks(blocks) => {
                blocks
                    .iter()
                    .map(|b| match b {
                        sinocode_models::types::ContentBlock::Text { text } => text.clone(),
                        sinocode_models::types::ContentBlock::Image { .. } => "[图片]".to_string(),
                        // R13-EXPORT-001 修复：原 `_ => None` 会把 ToolUse/ToolResult
                        // 内容块静默丢弃，导致导出文档看不到工具的调用参数与返回结果，
                        // 工具交流记录在导出中缺失。改为渲染为可读文本。
                        sinocode_models::types::ContentBlock::ToolUse { name, input, .. } => {
                            let input_txt = match serde_json::to_string_pretty(input) {
                                Ok(s) if s != "null" => s.trim().to_string(),
                                _ => "(无参数)".to_string(),
                            };
                            format!("[工具调用 {}]\n{}", name, input_txt)
                        }
                        sinocode_models::types::ContentBlock::ToolResult {
                            content,
                            is_error,
                            ..
                        } => {
                            let tag = if *is_error { "错误" } else { "结果" };
                            format!("[工具{}]\n{}", tag, content)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
    }

    /// 写入文件
    fn write_file(&self, content: &str, session_id: &str) -> Result<PathBuf, String> {
        let output_dir = self
            .config
            .output_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("."));

        // 确保输出目录存在
        std::fs::create_dir_all(&output_dir).map_err(|e| format!("创建输出目录失败: {}", e))?;

        // 生成文件名
        let filename = self.generate_filename(session_id);
        let file_path = output_dir.join(&filename);

        // 写入文件
        std::fs::write(&file_path, content).map_err(|e| format!("写入文件失败: {}", e))?;

        debug!("导出文件已写入: {}", file_path.display());
        Ok(file_path)
    }

    /// 生成文件名
    fn generate_filename(&self, session_id: &str) -> String {
        let prefix = self
            .config
            .filename_prefix
            .as_deref()
            .unwrap_or("sinocode_export");
        let ext = self.config.format.extension();
        // R12-EXPORT-001 修复：原先 `&session_id[..8]` 是字节切片，当 session_id 以
        // 中文等多字节前缀开头时，第 8 字节可能切在多字节字符中间，触发 UTF-8 越界 panic。
        // 改为按字符计数安全截取前 8 个字符。
        let short_id: String = session_id.chars().take(8).collect();
        let date = Utc::now().format("%Y%m%d_%H%M%S");
        format!("{}_{}_{}.{}", prefix, short_id, date, ext)
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// HTML 转义
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// 简单的 Markdown 转 HTML
fn markdown_to_html(text: &str) -> String {
    let mut result = html_escape(text);

    // 代码块 ```...```
    result = regex_replace_blocks(&result, "```", "</code></pre>", "<pre><code>");

    // 行内代码 `...`
    result = regex_replace_inline(&result, '`', "</code>", "<code>");

    // 粗体 **...**
    result = regex_replace_inline(&result, '*', "</strong>", "<strong>");

    // 换行
    result = result.replace("\n\n", "<br><br>");

    result
}

/// 替换块级标记
fn regex_replace_blocks(text: &str, marker: &str, end_tag: &str, start_tag: &str) -> String {
    let mut result = text.to_string();
    let mut i = 0;
    while let Some(start) = result[i..].find(marker) {
        let actual_start = i + start;
        let after_start = actual_start + marker.len();
        if let Some(end) = result[after_start..].find(marker) {
            let code_start = after_start;
            let code_end = after_start + end;
            let code = result[code_start..code_end].to_string();
            let replacement = format!("{}{}{}", start_tag, code, end_tag);
            result.replace_range(actual_start..code_end + marker.len(), &replacement);
            i = actual_start + replacement.len();
        } else {
            break;
        }
    }
    result
}

/// 替换行内标记
fn regex_replace_inline(text: &str, marker: char, end_tag: &str, start_tag: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let marker_str = marker.to_string();
    let double_marker = format!("{}{}", marker, marker);

    while i < chars.len() {
        if i + 1 < chars.len() && chars[i] == marker && chars[i + 1] == marker {
            // 跳过双标记（块级处理）
            result.push(chars[i]);
            result.push(chars[i + 1]);
            i += 2;
        } else if chars[i] == marker {
            // 查找结束标记
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == marker) {
                let inner: String = chars[i + 1..i + 1 + end].iter().collect();
                result.push_str(start_tag);
                result.push_str(&inner);
                result.push_str(end_tag);
                i += end + 2;
            } else {
                result.push(chars[i]);
                i += 1;
            }
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }

    // 移除未使用的变量
    let _ = marker_str;
    let _ = double_marker;

    result
}

// =============================================================================
// HTML 模板
// =============================================================================

const HTML_HEADER: &str = r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>SinoCode 对话历史</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; max-width: 900px; margin: 0 auto; padding: 20px; background: #f5f5f5; color: #333; }
        h1 { color: #1a73e8; border-bottom: 2px solid #1a73e8; padding-bottom: 10px; }
        .session { background: white; border-radius: 8px; padding: 20px; margin: 20px 0; box-shadow: 0 1px 3px rgba(0,0,0,0.1); }
        .metadata { background: #f8f9fa; padding: 10px 15px; border-radius: 4px; margin: 10px 0; font-size: 0.9em; }
        .message { padding: 10px 15px; margin: 10px 0; border-radius: 4px; }
        .message.user { background: #e3f2fd; }
        .message.assistant { background: #f3e5f5; }
        .message.tool { background: #fff3e0; font-size: 0.9em; }
        .message.system { background: #e8f5e9; }
        .role { font-weight: bold; margin-bottom: 5px; color: #555; }
        .content { white-space: pre-wrap; word-break: break-word; }
        .tool-call { margin: 5px 0; }
        .tool-call summary { cursor: pointer; color: #1a73e8; }
        .tool-call pre { background: #f5f5f5; padding: 10px; border-radius: 4px; overflow-x: auto; }
        pre code { background: #f5f5f5; padding: 2px 4px; border-radius: 3px; }
        hr { border: none; border-top: 1px solid #ddd; margin: 20px 0; }
    </style>
</head>
<body>
"#;

const HTML_FOOTER: &str = r#"</body>
</html>
"#;

// =============================================================================
// 便捷函数
// =============================================================================

/// 快速导出会话为 Markdown
///
/// # 参数
/// - `session`: 会话数据
/// - `output_dir`: 输出目录
///
/// # 返回
/// 导出结果
pub fn export_to_markdown(
    session: &ExportSessionData,
    output_dir: &Path,
) -> Result<ExportResult, String> {
    let config = ExportConfig {
        format: ExportFormat::Markdown,
        output_dir: Some(output_dir.to_path_buf()),
        ..Default::default()
    };
    let exporter = ConversationExporter::new(config);
    exporter.export_session(session)
}

/// 快速导出会话为 JSON
///
/// # 参数
/// - `session`: 会话数据
/// - `output_dir`: 输出目录
///
/// # 返回
/// 导出结果
pub fn export_to_json(
    session: &ExportSessionData,
    output_dir: &Path,
) -> Result<ExportResult, String> {
    let config = ExportConfig {
        format: ExportFormat::Json,
        output_dir: Some(output_dir.to_path_buf()),
        ..Default::default()
    };
    let exporter = ConversationExporter::new(config);
    exporter.export_session(session)
}

/// 快速导出会话为 HTML
///
/// # 参数
/// - `session`: 会话数据
/// - `output_dir`: 输出目录
///
/// # 返回
/// 导出结果
pub fn export_to_html(
    session: &ExportSessionData,
    output_dir: &Path,
) -> Result<ExportResult, String> {
    let config = ExportConfig {
        format: ExportFormat::Html,
        output_dir: Some(output_dir.to_path_buf()),
        ..Default::default()
    };
    let exporter = ConversationExporter::new(config);
    exporter.export_session(session)
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn create_test_session() -> ExportSessionData {
        use sinocode_models::types::MessageContent;
        ExportSessionData {
            session_id: "test-session-001".to_string(),
            title: Some("测试会话".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            model: Some("gpt-4".to_string()),
            messages: vec![
                ChatMessage {
                    id: None,
                    role: "user".to_string(),
                    content: MessageContent::Text(
                        "你好，请帮我写一个 Rust 函数".to_string(),
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                    thinking_signature: None,
                        timestamp_secs: None,
                },
                ChatMessage {
                    id: None,
                    role: "assistant".to_string(),
                    content: MessageContent::Text(
                        "好的，这是一个简单的 Rust 函数：\n\n```rust\nfn hello() {\n    println!(\"Hello, World!\");\n}\n```"
                            .to_string(),
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                    thinking_signature: None,
                        timestamp_secs: None,
                },
            ],
            message_count: 2,
        }
    }

    #[test]
    fn test_export_markdown() {
        let session = create_test_session();
        let temp_dir = std::env::temp_dir().join("sinocode_export_test");
        let _ = std::fs::create_dir_all(&temp_dir);

        let result = export_to_markdown(&session, &temp_dir);
        assert!(result.is_ok());
        let export = result.unwrap();
        assert!(export.file_path.exists());
        assert_eq!(export.format, ExportFormat::Markdown);
        assert_eq!(export.message_count, 2);

        // 清理
        let _ = std::fs::remove_file(&export.file_path);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[test]
    fn test_export_json() {
        let session = create_test_session();
        let temp_dir = std::env::temp_dir().join("sinocode_export_json_test");
        let _ = std::fs::create_dir_all(&temp_dir);

        let result = export_to_json(&session, &temp_dir);
        assert!(result.is_ok());
        let export = result.unwrap();
        assert!(export.file_path.exists());
        assert_eq!(export.format, ExportFormat::Json);

        // 清理
        let _ = std::fs::remove_file(&export.file_path);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[test]
    fn test_export_html() {
        let session = create_test_session();
        let temp_dir = std::env::temp_dir().join("sinocode_export_html_test");
        let _ = std::fs::create_dir_all(&temp_dir);

        let result = export_to_html(&session, &temp_dir);
        assert!(result.is_ok());
        let export = result.unwrap();
        assert!(export.file_path.exists());
        assert_eq!(export.format, ExportFormat::Html);

        // 清理
        let _ = std::fs::remove_file(&export.file_path);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[test]
    fn test_export_config_default() {
        let config = ExportConfig::default();
        assert_eq!(config.format, ExportFormat::Markdown);
        assert!(config.include_metadata);
        assert!(config.include_tool_calls);
        assert!(config.include_tool_results);
        assert!(!config.include_system_messages);
    }

    #[test]
    fn test_export_format_extension() {
        assert_eq!(ExportFormat::Markdown.extension(), "md");
        assert_eq!(ExportFormat::Json.extension(), "json");
        assert_eq!(ExportFormat::Html.extension(), "html");
        assert_eq!(ExportFormat::PlainText.extension(), "txt");
    }

    #[test]
    fn test_html_escape() {
        assert_eq!(html_escape("<script>"), "&lt;script&gt;");
        assert_eq!(html_escape("a & b"), "a &amp; b");
        assert_eq!(html_escape("\"hello\""), "&quot;hello&quot;");
    }

    #[test]
    fn test_filename_generation() {
        let exporter = ConversationExporter::default_exporter();
        let filename = exporter.generate_filename("test-session-12345678");
        assert!(filename.starts_with("sinocode_export_test-ses"));
        assert!(filename.ends_with(".md"));
    }

    /// R13-EXPORT-001 回归测试：文本导出时必须渲染 ToolUse/ToolResult 内容块，
    /// 不得静默丢弃，否则工具调用参数与返回结果在导出文档中缺失。
    #[test]
    fn test_extract_text_renders_tool_use_and_result() {
        use sinocode_models::types::{ContentBlock, MessageContent};
        let content = MessageContent::Blocks(vec![
            ContentBlock::Text {
                text: "开始".to_string(),
            },
            ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({ "path": "src/main.rs" }),
            },
            ContentBlock::ToolUse {
                id: "call_2".to_string(),
                name: "no_arg_tool".to_string(),
                input: serde_json::Value::Null,
            },
            ContentBlock::ToolResult {
                tool_use_id: "call_1".to_string(),
                content: "fn main() {}".to_string(),
                is_error: false,
            },
            ContentBlock::ToolResult {
                tool_use_id: "call_2".to_string(),
                content: "boom".to_string(),
                is_error: true,
            },
        ]);
        let exporter = ConversationExporter::default_exporter();
        let text = exporter.extract_text_content(&content);
        assert!(text.contains("开始"));
        assert!(text.contains("[工具调用 read_file]"));
        assert!(text.contains("src/main.rs"));
        assert!(text.contains("[工具调用 no_arg_tool]"));
        assert!(text.contains("(无参数)"));
        assert!(text.contains("[工具结果]"));
        assert!(text.contains("fn main() {}"));
        assert!(text.contains("[工具错误]"));
        assert!(text.contains("boom"));
    }
}
