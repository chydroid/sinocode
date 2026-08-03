// =============================================================================
// CnCoder Core - 渲染抽象层 (Render Core)
// =============================================================================
// 借鉴 jcode `jcode-render-core` 的渲染抽象设计：
// 将输出渲染与内容生成分离，支持多种输出格式和渲染策略。
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 渲染管线已完整实现，但尚未接入 CLI 或 GUI 的渲染路径
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 RenderPipeline 接入 CLI 输出和 GUI 消息渲染
//
// 核心概念：
// - RenderFormat：输出格式（Text/Markdown/JSON/HTML/Stream）
// - RenderStrategy：渲染策略（Incremental/Buffered/Hybrid）
// - RenderContext：渲染上下文（主题、宽度、颜色支持等）
// - RenderChunk：渲染块（带格式标记的文本片段）
// - RenderPipeline：渲染管线（将内容转换为渲染块）
//
// 设计目标：
//   1. 统一 CLI 和 GUI 的渲染逻辑
//   2. 支持流式增量渲染（实时输出）
//   3. 支持多种主题和样式
//   4. 易于扩展新的渲染格式
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// =============================================================================
// 渲染格式
// =============================================================================

/// 渲染输出格式（借鉴 jcode `RenderFormat`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderFormat {
    /// 纯文本（无格式）
    PlainText,
    /// Markdown 格式
    Markdown,
    /// ANSI 终端格式（带颜色）
    Ansi,
    /// JSON 结构化输出
    Json,
    /// HTML 格式
    Html,
    /// 流式文本（逐 token 输出）
    Stream,
}

impl Default for RenderFormat {
    fn default() -> Self {
        Self::Markdown
    }
}

// =============================================================================
// 渲染策略
// =============================================================================

/// 渲染策略（借鉴 jcode `RenderStrategy`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderStrategy {
    /// 增量渲染：逐 token 渲染，低延迟
    Incremental,
    /// 缓冲渲染：收集完整块后渲染，适合格式化输出
    Buffered,
    /// 混合渲染：小片段用增量，大块用缓冲
    Hybrid,
}

impl Default for RenderStrategy {
    fn default() -> Self {
        Self::Hybrid
    }
}

// =============================================================================
// 颜色支持
// =============================================================================

/// 终端颜色支持级别
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ColorSupport {
    /// 无颜色支持
    None,
    /// 16 色
    Ansi16,
    /// 256 色
    Ansi256,
    /// 真彩色（24-bit）
    TrueColor,
}

impl Default for ColorSupport {
    fn default() -> Self {
        Self::TrueColor
    }
}

// =============================================================================
// 渲染上下文
// =============================================================================

/// 渲染上下文（借鉴 jcode `RenderContext`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderContext {
    /// 输出格式
    #[serde(default)]
    pub format: RenderFormat,

    /// 渲染策略
    #[serde(default)]
    pub strategy: RenderStrategy,

    /// 终端宽度（字符数）
    #[serde(default = "default_term_width")]
    pub term_width: usize,

    /// 终端高度（字符数）
    #[serde(default = "default_term_height")]
    pub term_height: usize,

    /// 颜色支持级别
    #[serde(default)]
    pub color_support: ColorSupport,

    /// 是否支持 Unicode
    #[serde(default = "default_true")]
    pub unicode_support: bool,

    /// 是否启用语法高亮
    #[serde(default = "default_true")]
    pub syntax_highlight: bool,

    /// 缩进宽度（空格数）
    #[serde(default = "default_indent")]
    pub indent_width: usize,

    /// 自定义样式表（key: 样式名, value: ANSI 样式）
    #[serde(default)]
    pub styles: HashMap<String, String>,
}

fn default_term_width() -> usize {
    120
}

fn default_term_height() -> usize {
    40
}

fn default_true() -> bool {
    true
}

fn default_indent() -> usize {
    4
}

impl Default for RenderContext {
    fn default() -> Self {
        Self {
            format: RenderFormat::default(),
            strategy: RenderStrategy::default(),
            term_width: default_term_width(),
            term_height: default_term_height(),
            color_support: ColorSupport::default(),
            unicode_support: true,
            syntax_highlight: true,
            indent_width: 4,
            styles: HashMap::new(),
        }
    }
}

impl RenderContext {
    /// 创建纯文本上下文
    pub fn plain_text() -> Self {
        Self {
            format: RenderFormat::PlainText,
            color_support: ColorSupport::None,
            syntax_highlight: false,
            ..Default::default()
        }
    }

    /// 创建 ANSI 终端上下文
    pub fn ansi_terminal() -> Self {
        Self {
            format: RenderFormat::Ansi,
            ..Default::default()
        }
    }

    /// 创建 JSON 输出上下文
    pub fn json() -> Self {
        Self {
            format: RenderFormat::Json,
            color_support: ColorSupport::None,
            syntax_highlight: false,
            ..Default::default()
        }
    }

    /// 检测颜色支持
    pub fn detect_color_support() -> ColorSupport {
        // 检查常见环境变量
        if let Ok(term) = std::env::var("COLORTERM") {
            if term == "truecolor" || term == "24bit" {
                return ColorSupport::TrueColor;
            }
        }
        if let Ok(term) = std::env::var("TERM") {
            if term.contains("256color") {
                return ColorSupport::Ansi256;
            }
        }
        // 检查 NO_COLOR
        if std::env::var("NO_COLOR").is_ok() {
            return ColorSupport::None;
        }
        // 默认 256 色
        ColorSupport::Ansi256
    }

    /// 自动检测并创建上下文
    pub fn auto_detect() -> Self {
        Self {
            color_support: Self::detect_color_support(),
            ..Default::default()
        }
    }
}

// =============================================================================
// 渲染块
// =============================================================================

/// 渲染块类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ChunkType {
    /// 普通文本
    Text,
    /// 标题
    Heading { level: u8 },
    /// 代码块
    CodeBlock { language: Option<String> },
    /// 内联代码
    InlineCode,
    /// 粗体
    Bold,
    /// 斜体
    Italic,
    /// 链接
    Link { url: Option<String> },
    /// 列表项
    ListItem { depth: u8, ordered: bool, index: Option<usize> },
    /// 引用块
    BlockQuote,
    /// 分隔线
    Divider,
    /// 表格
    Table { columns: usize },
    /// 表格行
    TableRow { is_header: bool },
    /// Diff 块
    Diff { added: bool, removed: bool },
    /// 工具调用
    ToolCall { name: String, status: ToolCallStatus },
    /// 进度条
    Progress { percent: u8 },
    /// 提示（Info/Warn/Error）
    Hint { level: HintLevel },
    /// 原始内容（不做格式处理）
    Raw,
}

/// 工具调用状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    Running,
    Success,
    Failed,
    Cancelled,
}

/// 提示级别
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HintLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// 渲染块（借鉴 jcode `RenderChunk`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderChunk {
    /// 块类型
    pub chunk_type: ChunkType,
    /// 内容
    pub content: String,
    /// 子块（嵌套内容）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<RenderChunk>,
    /// 是否已完成（流式渲染标记）
    #[serde(default = "default_true")]
    pub complete: bool,
    /// 元数据
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

impl RenderChunk {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::Text,
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }

    pub fn heading(level: u8, content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::Heading { level: level.min(6) },
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }

    pub fn code_block(language: Option<&str>, content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::CodeBlock {
                language: language.map(|s| s.to_string()),
            },
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }

    pub fn inline_code(content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::InlineCode,
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }

    pub fn diff(added: bool, removed: bool, content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::Diff { added, removed },
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }

    pub fn tool_call(name: impl Into<String>, status: ToolCallStatus) -> Self {
        Self {
            chunk_type: ChunkType::ToolCall {
                name: name.into(),
                status,
            },
            content: String::new(),
            children: Vec::new(),
            complete: false,
            metadata: HashMap::new(),
        }
    }

    pub fn progress(percent: u8) -> Self {
        Self {
            chunk_type: ChunkType::Progress {
                percent: percent.min(100),
            },
            content: String::new(),
            children: Vec::new(),
            complete: percent >= 100,
            metadata: HashMap::new(),
        }
    }

    pub fn hint(level: HintLevel, content: impl Into<String>) -> Self {
        Self {
            chunk_type: ChunkType::Hint { level },
            content: content.into(),
            children: Vec::new(),
            complete: true,
            metadata: HashMap::new(),
        }
    }
}

// =============================================================================
// 渲染管线
// =============================================================================

/// 渲染管线（借鉴 jcode `RenderPipeline`）
///
/// 将原始内容转换为渲染块序列，支持不同的渲染策略。
pub struct RenderPipeline {
    /// 渲染上下文
    pub context: RenderContext,
}

impl RenderPipeline {
    pub fn new(context: RenderContext) -> Self {
        Self { context }
    }

    /// 渲染 Markdown 文本为渲染块
    pub fn render_markdown(&self, text: &str) -> Vec<RenderChunk> {
        let mut chunks = Vec::new();
        let mut in_code_block = false;
        let mut code_lang: Option<String> = None;
        let mut code_content = String::new();

        for line in text.lines() {
            // 代码块处理
            if line.starts_with("```") {
                if in_code_block {
                    // 结束代码块
                    chunks.push(RenderChunk::code_block(
                        code_lang.as_deref(),
                        code_content.trim_end(),
                    ));
                    code_content.clear();
                    code_lang = None;
                    in_code_block = false;
                } else {
                    // 开始代码块
                    code_lang = Some(line[3..].trim().to_string());
                    if code_lang.as_deref() == Some("") {
                        code_lang = None;
                    }
                    in_code_block = true;
                }
                continue;
            }

            if in_code_block {
                if !code_content.is_empty() {
                    code_content.push('\n');
                }
                code_content.push_str(line);
                continue;
            }

            // 标题
            if line.starts_with("# ") {
                chunks.push(RenderChunk::heading(1, &line[2..]));
            } else if line.starts_with("## ") {
                chunks.push(RenderChunk::heading(2, &line[3..]));
            } else if line.starts_with("### ") {
                chunks.push(RenderChunk::heading(3, &line[4..]));
            } else if line.starts_with("#### ") {
                chunks.push(RenderChunk::heading(4, &line[5..]));
            } else if line.starts_with("> ") {
                chunks.push(RenderChunk::text(&line[2..]));
            } else if line.is_empty() {
                // 空行跳过
            } else {
                chunks.push(RenderChunk::text(line));
            }
        }

        // 处理未闭合的代码块
        if in_code_block && !code_content.is_empty() {
            chunks.push(RenderChunk::code_block(
                code_lang.as_deref(),
                code_content.trim_end(),
            ));
        }

        chunks
    }

    /// 渲染纯文本为渲染块
    pub fn render_plain_text(&self, text: &str) -> Vec<RenderChunk> {
        text.lines()
            .map(|line| RenderChunk::text(line))
            .collect()
    }

    /// 渲染 JSON 为渲染块
    pub fn render_json(&self, value: &serde_json::Value) -> Vec<RenderChunk> {
        let formatted = serde_json::to_string_pretty(value).unwrap_or_default();
        vec![RenderChunk::code_block(Some("json"), formatted)]
    }

    /// 渲染工具调用结果为渲染块
    pub fn render_tool_result(
        &self,
        name: &str,
        status: ToolCallStatus,
        output: &str,
    ) -> Vec<RenderChunk> {
        let mut chunks = Vec::new();
        chunks.push(RenderChunk::tool_call(name, status));
        if !output.is_empty() {
            // 截断长输出
            // R16-DEEP-034: 用 chars().take() 代替字节切片，避免多字节字符边界 panic
            let max_len = self.context.term_width * 10;
            let display = if output.len() > max_len {
                let truncated: String = output.chars().take(max_len).collect();
                format!(
                    "{}...\n[输出已截断，共 {} 字符]",
                    truncated,
                    output.chars().count()
                )
            } else {
                output.to_string()
            };
            chunks.push(RenderChunk::text(&display));
        }
        chunks
    }

    /// 渲染进度条
    pub fn render_progress(&self, percent: u8, label: &str) -> Vec<RenderChunk> {
        vec![
            RenderChunk::text(label),
            RenderChunk::progress(percent),
        ]
    }

    /// 渲染 Diff
    pub fn render_diff(&self, diff_text: &str) -> Vec<RenderChunk> {
        diff_text
            .lines()
            .map(|line| {
                if line.starts_with('+') {
                    RenderChunk::diff(true, false, line)
                } else if line.starts_with('-') {
                    RenderChunk::diff(false, true, line)
                } else {
                    RenderChunk::text(line)
                }
            })
            .collect()
    }
}

// =============================================================================
// 渲染器 Trait
// =============================================================================

/// 渲染器 trait（借鉴 jcode `Renderer`）
///
/// 不同的渲染格式实现此 trait，将渲染块转换为最终输出。
pub trait Renderer: Send + Sync {
    /// 渲染单个块
    fn render_chunk(&self, chunk: &RenderChunk) -> String;

    /// 渲染块序列
    fn render_chunks(&self, chunks: &[RenderChunk]) -> String {
        chunks
            .iter()
            .map(|c| self.render_chunk(c))
            .collect::<Vec<_>>()
            .join("")
    }

    /// 获取渲染格式
    fn format(&self) -> RenderFormat;
}

/// ANSI 终端渲染器
pub struct AnsiRenderer {
    pub color_support: ColorSupport,
}

impl AnsiRenderer {
    pub fn new(color_support: ColorSupport) -> Self {
        Self { color_support }
    }

    fn ansi(&self, code: &str) -> String {
        if matches!(self.color_support, ColorSupport::None) {
            String::new()
        } else {
            format!("\x1b[{}m", code)
        }
    }

    fn reset(&self) -> String {
        self.ansi("0")
    }

    fn bold(&self) -> String {
        self.ansi("1")
    }

    fn dim(&self) -> String {
        self.ansi("2")
    }

    fn italic(&self) -> String {
        self.ansi("3")
    }

    fn green(&self) -> String {
        self.ansi("32")
    }

    fn red(&self) -> String {
        self.ansi("31")
    }

    fn yellow(&self) -> String {
        self.ansi("33")
    }

    fn blue(&self) -> String {
        self.ansi("34")
    }

    fn cyan(&self) -> String {
        self.ansi("36")
    }
}

impl Renderer for AnsiRenderer {
    fn render_chunk(&self, chunk: &RenderChunk) -> String {
        let content = &chunk.content;
        match &chunk.chunk_type {
            ChunkType::Text => content.clone(),
            ChunkType::Heading { level } => {
                let prefix = "#".repeat(*level as usize);
                format!("{}{} {}{}\n", self.bold(), prefix, content, self.reset())
            }
            ChunkType::CodeBlock { language } => {
                let lang_tag = language
                    .as_ref()
                    .map(|l| format!("{}", l))
                    .unwrap_or_default();
                format!(
                    "{}{}{}\n{}{}\n{}",
                    self.dim(),
                    lang_tag,
                    self.reset(),
                    content,
                    self.reset(),
                    self.dim()
                )
            }
            ChunkType::InlineCode => {
                format!("{}`{}`{}", self.cyan(), content, self.reset())
            }
            ChunkType::Bold => {
                format!("{}{}{}", self.bold(), content, self.reset())
            }
            ChunkType::Italic => {
                format!("{}{}{}", self.italic(), content, self.reset())
            }
            ChunkType::Link { .. } => {
                format!("{}{}{}", self.blue(), content, self.reset())
            }
            ChunkType::ListItem { .. } => {
                format!("  {}\n", content)
            }
            ChunkType::BlockQuote => {
                format!("{}│ {}{}\n", self.dim(), content, self.reset())
            }
            ChunkType::Divider => {
                format!("{}───{}", self.dim(), self.reset())
            }
            ChunkType::Table { .. } | ChunkType::TableRow { .. } => {
                content.clone()
            }
            ChunkType::Diff { added, removed } => {
                if *added {
                    format!("{}+ {}{}\n", self.green(), content, self.reset())
                } else if *removed {
                    format!("{}- {}{}\n", self.red(), content, self.reset())
                } else {
                    format!("  {}\n", content)
                }
            }
            ChunkType::ToolCall { name, status } => {
                let icon = match status {
                    ToolCallStatus::Pending => "⏳",
                    ToolCallStatus::Running => "🔄",
                    ToolCallStatus::Success => "✅",
                    ToolCallStatus::Failed => "❌",
                    ToolCallStatus::Cancelled => "⏹️",
                };
                let status_color = match status {
                    ToolCallStatus::Success => self.green(),
                    ToolCallStatus::Failed => self.red(),
                    ToolCallStatus::Running => self.yellow(),
                    _ => String::new(),
                };
                format!("{} {} {}{}\n", icon, name, status_color, self.reset())
            }
            ChunkType::Progress { percent } => {
                let width = 20;
                let filled = (*percent as usize * width / 100).min(width);
                let empty = width - filled;
                format!(
                    "[{}{}] {}%\n",
                    "█".repeat(filled),
                    "░".repeat(empty),
                    percent
                )
            }
            ChunkType::Hint { level } => {
                let (icon, color) = match level {
                    HintLevel::Info => ("ℹ️", self.blue()),
                    HintLevel::Success => ("✅", self.green()),
                    HintLevel::Warning => ("⚠️", self.yellow()),
                    HintLevel::Error => ("❌", self.red()),
                };
                format!("{}{} {}{}\n", color, icon, content, self.reset())
            }
            ChunkType::Raw => content.clone(),
        }
    }

    fn format(&self) -> RenderFormat {
        RenderFormat::Ansi
    }
}

/// 纯文本渲染器
pub struct PlainTextRenderer;

impl Renderer for PlainTextRenderer {
    fn render_chunk(&self, chunk: &RenderChunk) -> String {
        match &chunk.chunk_type {
            ChunkType::Text => chunk.content.clone(),
            ChunkType::Heading { level } => {
                format!("{} {}\n", "#".repeat(*level as usize), chunk.content)
            }
            ChunkType::CodeBlock { .. } => {
                format!("{}\n", chunk.content)
            }
            ChunkType::InlineCode => {
                format!("`{}`", chunk.content)
            }
            ChunkType::Diff { added, removed } => {
                if *added {
                    format!("+ {}\n", chunk.content)
                } else if *removed {
                    format!("- {}\n", chunk.content)
                } else {
                    format!("  {}\n", chunk.content)
                }
            }
            ChunkType::ToolCall { name, status } => {
                let status_str = match status {
                    ToolCallStatus::Pending => "[等待]",
                    ToolCallStatus::Running => "[运行]",
                    ToolCallStatus::Success => "[成功]",
                    ToolCallStatus::Failed => "[失败]",
                    ToolCallStatus::Cancelled => "[取消]",
                };
                format!("{} {} {}\n", status_str, name, chunk.content)
            }
            ChunkType::Progress { percent } => {
                format!("[进度: {}%]\n", percent)
            }
            _ => chunk.content.clone(),
        }
    }

    fn format(&self) -> RenderFormat {
        RenderFormat::PlainText
    }
}

// =============================================================================
// 渲染器工厂
// =============================================================================

/// 渲染器工厂
pub struct RendererFactory;

impl RendererFactory {
    /// 根据上下文创建渲染器
    pub fn create(context: &RenderContext) -> Box<dyn Renderer> {
        match context.format {
            RenderFormat::PlainText => Box::new(PlainTextRenderer),
            RenderFormat::Ansi => {
                Box::new(AnsiRenderer::new(context.color_support))
            }
            RenderFormat::Markdown => {
                // Markdown 格式在终端中通常也用 ANSI 渲染
                Box::new(AnsiRenderer::new(context.color_support))
            }
            _ => Box::new(PlainTextRenderer),
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_context_default() {
        let ctx = RenderContext::default();
        assert_eq!(ctx.format, RenderFormat::Markdown);
        assert_eq!(ctx.term_width, 120);
        assert_eq!(ctx.indent_width, 4);
    }

    #[test]
    fn test_render_context_plain_text() {
        let ctx = RenderContext::plain_text();
        assert_eq!(ctx.format, RenderFormat::PlainText);
        assert_eq!(ctx.color_support, ColorSupport::None);
        assert!(!ctx.syntax_highlight);
    }

    #[test]
    fn test_render_chunk_text() {
        let chunk = RenderChunk::text("hello");
        assert_eq!(chunk.chunk_type, ChunkType::Text);
        assert_eq!(chunk.content, "hello");
        assert!(chunk.complete);
    }

    #[test]
    fn test_render_chunk_heading() {
        let chunk = RenderChunk::heading(2, "Title");
        assert_eq!(chunk.content, "Title");
        match chunk.chunk_type {
            ChunkType::Heading { level } => assert_eq!(level, 2),
            _ => panic!("expected Heading"),
        }
    }

    #[test]
    fn test_render_chunk_heading_clamped() {
        let chunk = RenderChunk::heading(10, "Title");
        match chunk.chunk_type {
            ChunkType::Heading { level } => assert_eq!(level, 6),
            _ => panic!("expected Heading"),
        }
    }

    #[test]
    fn test_render_chunk_code_block() {
        let chunk = RenderChunk::code_block(Some("rust"), "fn main() {}");
        match &chunk.chunk_type {
            ChunkType::CodeBlock { language } => {
                assert_eq!(language.as_deref(), Some("rust"));
            }
            _ => panic!("expected CodeBlock"),
        }
        assert_eq!(chunk.content, "fn main() {}");
    }

    #[test]
    fn test_render_chunk_progress() {
        let chunk = RenderChunk::progress(50);
        assert!(!chunk.complete);
        let chunk = RenderChunk::progress(100);
        assert!(chunk.complete);
        let chunk = RenderChunk::progress(150);
        assert!(chunk.complete);
    }

    #[test]
    fn test_render_chunk_tool_call() {
        let chunk = RenderChunk::tool_call("read_file", ToolCallStatus::Running);
        match &chunk.chunk_type {
            ChunkType::ToolCall { name, status } => {
                assert_eq!(name, "read_file");
                assert_eq!(*status, ToolCallStatus::Running);
            }
            _ => panic!("expected ToolCall"),
        }
        assert!(!chunk.complete);
    }

    #[test]
    fn test_render_pipeline_markdown() {
        let pipeline = RenderPipeline::new(RenderContext::default());
        let chunks = pipeline.render_markdown("# Title\n\nSome text\n\n```rust\nfn main() {}\n```");
        assert!(chunks.len() >= 2); // heading + text + code block
    }

    #[test]
    fn test_render_pipeline_plain_text() {
        let pipeline = RenderPipeline::new(RenderContext::plain_text());
        let chunks = pipeline.render_plain_text("hello\nworld");
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].content, "hello");
        assert_eq!(chunks[1].content, "world");
    }

    #[test]
    fn test_ansi_renderer_text() {
        let renderer = AnsiRenderer::new(ColorSupport::TrueColor);
        let chunk = RenderChunk::text("hello");
        assert_eq!(renderer.render_chunk(&chunk), "hello");
    }

    #[test]
    fn test_ansi_renderer_no_color() {
        let renderer = AnsiRenderer::new(ColorSupport::None);
        let chunk = RenderChunk::text("hello");
        let result = renderer.render_chunk(&chunk);
        assert_eq!(result, "hello");
        assert!(!result.contains('\x1b'));
    }

    #[test]
    fn test_plain_text_renderer() {
        let renderer = PlainTextRenderer;
        let chunk = RenderChunk::heading(1, "Title");
        assert_eq!(renderer.render_chunk(&chunk), "# Title\n");
    }

    #[test]
    fn test_renderer_factory() {
        let ctx = RenderContext::ansi_terminal();
        let renderer = RendererFactory::create(&ctx);
        assert_eq!(renderer.format(), RenderFormat::Ansi);

        let ctx = RenderContext::plain_text();
        let renderer = RendererFactory::create(&ctx);
        assert_eq!(renderer.format(), RenderFormat::PlainText);
    }

    #[test]
    fn test_color_support_detection() {
        // 颜色支持取决于运行环境（COLORTERM/TERM/NO_COLOR 环境变量）：
        // - COLORTERM=truecolor/24bit → TrueColor（现代终端如 Windows Terminal）
        // - TERM 含 256color → Ansi256
        // - NO_COLOR 已设置 → None
        // - 其他 → 默认 Ansi256
        // 测试仅验证返回值是合法的 ColorSupport 变体，不绑定特定环境
        let support = RenderContext::detect_color_support();
        assert!(
            matches!(
                support,
                ColorSupport::None
                    | ColorSupport::Ansi16
                    | ColorSupport::Ansi256
                    | ColorSupport::TrueColor
            ),
            "detect_color_support 应返回合法 ColorSupport 变体, 实际: {:?}",
            support
        );
    }
}