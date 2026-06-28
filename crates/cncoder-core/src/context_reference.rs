//! @ 引用上下文系统
//!
//! 支持在用户消息中引用文件、符号、文档等，系统自动展开为实际内容
//! 注入到 Agent 上下文。这是 Cursor 和 Continue 的核心 UX 特性。
//!
//! # 语法
//!
//! - `@file:path/to/file.rs`        - 引用文件内容
//! - `@symbol:function_name`        - 引用符号定义
//! - `@docs:keyword`                - 引用文档段落
//! - `@url:https://example.com`     - 引用 URL 内容（提示由 web_fetch 工具获取）
//!
//! # 展开
//!
//! 展开后的内容会追加到原始消息末尾，格式如下：
//!
//! ```text
//! 原始消息文本
//!
//! --- 引用上下文 ---
//! [文件: src/main.rs]
//! <文件内容>
//! [符号: function_name]
//! <符号定义>
//! ```

use crate::token_counter::TokenCounter;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

/// 引用类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceType {
    /// 文件引用：@file:path
    File,
    /// 符号引用：@symbol:name
    Symbol,
    /// 文档引用：@docs:keyword
    Docs,
    /// URL 引用：@url:url
    Url,
}

/// 解析出的引用
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextReference {
    /// 引用类型
    pub ref_type: ReferenceType,
    /// 引用目标（路径 / 符号名 / 关键词 / URL）
    pub target: String,
    /// 原始文本（如 `@file:src/main.rs`）
    pub raw: String,
}

/// 引用展开结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpandedReference {
    /// 对应的引用
    pub reference: ContextReference,
    /// 展开后的内容
    pub content: String,
    /// 内容的 token 估算
    pub estimated_tokens: usize,
    /// 是否成功展开
    pub success: bool,
    /// 失败原因（如果失败）
    pub error: Option<String>,
}

/// 需要忽略的目录（避免扫描构建产物、依赖等）
const IGNORED_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    "env",
    ".tox",
    ".cache",
    "coverage",
    ".next",
    ".nuxt",
    "out",
    "vendor",
    ".idea",
    ".vscode",
    ".cncoder",
];

/// 视为源代码的文件扩展名
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "ts", "tsx", "jsx", "go", "java", "c", "cpp", "h", "hpp", "cc", "cxx", "rb",
    "swift", "kt", "scala", "cs", "php", "m", "mm",
];

/// 符号定义关键字（多语言）
const SYMBOL_KEYWORDS: &[&str] = &[
    "fn",
    "function",
    "def",
    "class",
    "struct",
    "enum",
    "interface",
    "impl",
    "trait",
    "async fn",
    "pub fn",
    "pub async fn",
    "func",
    "fun",
    "void",
    "int",
    "public",
    "private",
    "protected",
    "static",
];

/// 文件读取上限：10000 行
const MAX_FILE_LINES: usize = 10_000;
/// 文件读取上限：100 KB
const MAX_FILE_BYTES: usize = 100 * 1024;
/// 符号/文档搜索时最多扫描的文件数
const MAX_SCAN_FILES: usize = 500;
/// 符号/文档搜索时最多返回的匹配数
const MAX_MATCHES: usize = 5;
/// 符号定义上下文行数（前后各取的行数）
const SYMBOL_CONTEXT_LINES: usize = 2;

// =============================================================================
// 公共 API
// =============================================================================

/// 从文本中解析所有 @ 引用
///
/// 支持 `@file:path` `@symbol:name` `@docs:keyword` `@url:url` 语法。
/// 不解析代码块中的 @（围栏代码块 ` ``` ` 和行内代码 ` ` 内的 @ 会被跳过）。
///
/// # 示例
///
/// ```
/// use cncoder_core::context_reference::parse_references;
///
/// let refs = parse_references("请查看 @file:src/main.rs 和 @symbol:my_func");
/// assert_eq!(refs.len(), 2);
/// ```
pub fn parse_references(text: &str) -> Vec<ContextReference> {
    let re = Regex::new(r"@(?P<type>file|symbol|docs|url):(?P<target>[^\s]+)").unwrap();
    let mut refs = Vec::new();
    let mut in_fenced = false;

    for line in text.lines() {
        // 检测围栏代码块边界（``` 或 ~~~）
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fenced = !in_fenced;
            continue;
        }
        if in_fenced {
            continue;
        }
        // 移除行内代码块内容（` ... `），避免解析其中的 @
        let cleaned = strip_inline_code(line);
        for caps in re.captures_iter(&cleaned) {
            let match_start = caps
                .get(0)
                .map(|m| m.start())
                .unwrap_or(0);
            // @ 前的字符不能是字母数字或下划线（避免匹配邮箱、标识符中间的 @）
            let before_ok = match_start == 0
                || !is_ident_char(cleaned.as_bytes()[match_start - 1] as char);
            if !before_ok {
                continue;
            }
            let ref_type = match &caps["type"] {
                "file" => ReferenceType::File,
                "symbol" => ReferenceType::Symbol,
                "docs" => ReferenceType::Docs,
                "url" => ReferenceType::Url,
                _ => continue,
            };
            refs.push(ContextReference {
                ref_type,
                target: caps["target"].to_string(),
                raw: caps[0].to_string(),
            });
        }
    }

    refs
}

/// 展开单个引用为实际内容
///
/// # 参数
/// - `reference`: 要展开的引用
/// - `working_dir`: 工作目录，用于解析相对路径和搜索符号/文档
pub async fn expand_reference(
    reference: &ContextReference,
    working_dir: &str,
) -> ExpandedReference {
    match reference.ref_type {
        ReferenceType::File => expand_file(reference, working_dir).await,
        ReferenceType::Symbol => expand_symbol(reference, working_dir),
        ReferenceType::Docs => expand_docs(reference, working_dir),
        ReferenceType::Url => expand_url(reference),
    }
}

/// 展开文本中的所有引用，返回展开后的文本和引用详情
///
/// 展开后的内容会追加到原始消息末尾，以 `--- 引用上下文 ---` 分隔。
/// 原始消息中的 @ 引用文本保持不变。
pub async fn expand_references_in_text(
    text: &str,
    working_dir: &str,
) -> (String, Vec<ExpandedReference>) {
    let refs = parse_references(text);
    if refs.is_empty() {
        return (text.to_string(), Vec::new());
    }

    let mut expansions = Vec::with_capacity(refs.len());
    let mut context_blocks = Vec::new();

    for reference in &refs {
        let expanded = expand_reference(reference, working_dir).await;
        let label = reference_label(reference);
        if expanded.success {
            context_blocks.push(format!("{}\n{}\n", label, expanded.content));
            debug!(
                "引用展开成功: {} ({} tokens)",
                reference.raw, expanded.estimated_tokens
            );
        } else {
            let err = expanded.error.as_deref().unwrap_or("未知错误");
            context_blocks.push(format!("{}\n[展开失败: {}]\n", label, err));
            debug!("引用展开失败: {} - {}", reference.raw, err);
        }
        expansions.push(expanded);
    }

    let mut result = String::new();
    result.push_str(text);
    result.push_str("\n\n--- 引用上下文 ---\n\n");
    for block in &context_blocks {
        result.push_str(block);
        result.push('\n');
    }

    (result, expansions)
}

// =============================================================================
// 内部实现：各类引用的展开
// =============================================================================

/// 展开文件引用：读取文件内容，限制最大 10000 行或 100KB
async fn expand_file(reference: &ContextReference, working_dir: &str) -> ExpandedReference {
    let target_path = Path::new(&reference.target);
    // 相对路径基于工作目录解析
    let full_path = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        Path::new(working_dir).join(target_path)
    };

    match tokio::fs::read_to_string(&full_path).await {
        Ok(content) => {
            let mut final_content = content;
            let mut truncated = false;

            // 字节上限截断
            if final_content.len() > MAX_FILE_BYTES {
                final_content = safe_truncate(&final_content, MAX_FILE_BYTES).to_string();
                truncated = true;
            }

            // 行数上限截断
            let lines: Vec<&str> = final_content.lines().collect();
            if lines.len() > MAX_FILE_LINES {
                final_content = lines[..MAX_FILE_LINES].join("\n");
                truncated = true;
            }

            if truncated {
                final_content.push_str("\n\n[引用文件过大，已截断到 ");
                final_content.push_str(&format!("{} 行 / {} KB]", MAX_FILE_LINES, MAX_FILE_BYTES / 1024));
            }

            let tokens = TokenCounter::count_tokens(&final_content);
            ExpandedReference {
                reference: reference.clone(),
                content: final_content,
                estimated_tokens: tokens,
                success: true,
                error: None,
            }
        }
        Err(e) => ExpandedReference {
            reference: reference.clone(),
            content: String::new(),
            estimated_tokens: 0,
            success: false,
            error: Some(format!("读取文件 '{}' 失败: {}", full_path.display(), e)),
        },
    }
}

/// 展开符号引用：在工作目录下搜索符号定义，返回匹配行及前后几行
fn expand_symbol(reference: &ContextReference, working_dir: &str) -> ExpandedReference {
    let symbol_name = &reference.target;
    let root = Path::new(working_dir);

    // 收集源代码文件
    let mut files = Vec::new();
    collect_files(root, &mut files, MAX_SCAN_FILES, is_source_file);

    let mut matches = Vec::new();
    for path in &files {
        if matches.len() >= MAX_MATCHES {
            break;
        }
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if matches.len() >= MAX_MATCHES {
                break;
            }
            // 行中包含符号定义关键字
            let has_keyword = SYMBOL_KEYWORDS.iter().any(|kw| line.contains(kw));
            if !has_keyword {
                continue;
            }
            // 精确匹配符号名（词边界）
            if !is_word_boundary_match(line, symbol_name) {
                continue;
            }
            let start = i.saturating_sub(SYMBOL_CONTEXT_LINES);
            let end = (i + SYMBOL_CONTEXT_LINES + 1).min(lines.len());
            let snippet = lines[start..end]
                .iter()
                .enumerate()
                .map(|(j, l)| format!("{:>6}\t{}", start + j + 1, l))
                .collect::<Vec<_>>()
                .join("\n");
            matches.push(format!("// 文件: {}\n{}", path.display(), snippet));
        }
    }

    if matches.is_empty() {
        ExpandedReference {
            reference: reference.clone(),
            content: String::new(),
            estimated_tokens: 0,
            success: false,
            error: Some(format!("未找到符号定义: {}", symbol_name)),
        }
    } else {
        let content = matches.join("\n\n");
        let tokens = TokenCounter::count_tokens(&content);
        ExpandedReference {
            reference: reference.clone(),
            content,
            estimated_tokens: tokens,
            success: true,
            error: None,
        }
    }
}

/// 展开文档引用：搜索工作目录下 .md 文件，返回包含关键词的段落
fn expand_docs(reference: &ContextReference, working_dir: &str) -> ExpandedReference {
    let keyword = reference.target.to_lowercase();
    let root = Path::new(working_dir);

    // 收集 Markdown 文件
    let mut files = Vec::new();
    collect_files(root, &mut files, MAX_SCAN_FILES, is_markdown_file);

    let mut matches = Vec::new();
    'outer: for path in &files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        // 按空行分割段落
        for para in content.split("\n\n") {
            if matches.len() >= MAX_MATCHES {
                break 'outer;
            }
            if para.to_lowercase().contains(&keyword) {
                let trimmed = para.trim();
                if !trimmed.is_empty() {
                    matches.push(format!(
                        "// 文件: {}\n{}",
                        path.display(),
                        trimmed
                    ));
                }
            }
        }
    }

    if matches.is_empty() {
        ExpandedReference {
            reference: reference.clone(),
            content: String::new(),
            estimated_tokens: 0,
            success: false,
            error: Some(format!("未找到文档关键词: {}", reference.target)),
        }
    } else {
        let content = matches.join("\n\n");
        let tokens = TokenCounter::count_tokens(&content);
        ExpandedReference {
            reference: reference.clone(),
            content,
            estimated_tokens: tokens,
            success: true,
            error: None,
        }
    }
}

/// 展开 URL 引用：返回提示信息（实际 URL 获取由 web_fetch 工具负责）
fn expand_url(reference: &ContextReference) -> ExpandedReference {
    let content = format!(
        "URL 引用: {}\n（提示：URL 内容获取由 web_fetch 工具负责，请使用 web_fetch 工具获取该 URL 的实际内容）",
        reference.target
    );
    let tokens = TokenCounter::count_tokens(&content);
    ExpandedReference {
        reference: reference.clone(),
        content,
        estimated_tokens: tokens,
        success: true,
        error: None,
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 将行内代码（` ... `）替换为等宽空格，避免解析其中的 @
fn strip_inline_code(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
            result.push(' ');
        } else if in_code {
            result.push(' ');
        } else {
            result.push(ch);
        }
    }
    result
}

/// 安全截断字符串到指定字节数（不破坏 UTF-8 字符边界）
fn safe_truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 判断字符是否为标识符字符（字母、数字、下划线）
fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// 检查符号名是否在行中作为完整单词出现（前后为非标识符字符）
fn is_word_boundary_match(line: &str, name: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = line[start..].find(name) {
        let abs_pos = start + pos;
        let before_ok = abs_pos == 0
            || !is_ident_char(line.as_bytes()[abs_pos - 1] as char);
        let after_pos = abs_pos + name.len();
        let after_ok = after_pos >= line.len()
            || !is_ident_char(line.as_bytes()[after_pos] as char);
        if before_ok && after_ok {
            return true;
        }
        start = abs_pos + name.len();
    }
    false
}

/// 判断路径是否为源代码文件
fn is_source_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some(ext) if SOURCE_EXTENSIONS.contains(&ext)
    )
}

/// 判断路径是否为 Markdown 文件
fn is_markdown_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("md") | Some("markdown")
    )
}

/// 递归收集文件，跳过忽略目录，最多收集 max_files 个
///
/// 使用函数指针 `fn(&Path) -> bool` 而非泛型，避免递归调用时
/// 产生无限类型嵌套（`&&&&...F`）。
fn collect_files(
    dir: &Path,
    files: &mut Vec<PathBuf>,
    max_files: usize,
    filter: fn(&Path) -> bool,
) {
    if files.len() >= max_files {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if files.len() >= max_files {
            return;
        }
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // 跳过隐藏文件/目录和忽略目录
        if name.starts_with('.') || IGNORED_DIRS.contains(&name) {
            continue;
        }
        if path.is_dir() {
            collect_files(&path, files, max_files, filter);
        } else if filter(&path) {
            files.push(path);
        }
    }
}

/// 生成引用的标签文本
fn reference_label(reference: &ContextReference) -> String {
    match reference.ref_type {
        ReferenceType::File => format!("[文件: {}]", reference.target),
        ReferenceType::Symbol => format!("[符号: {}]", reference.target),
        ReferenceType::Docs => format!("[文档: {}]", reference.target),
        ReferenceType::Url => format!("[URL: {}]", reference.target),
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_file_reference() {
        let refs = parse_references("请查看 @file:src/main.rs 这个文件");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].ref_type, ReferenceType::File);
        assert_eq!(refs[0].target, "src/main.rs");
        assert_eq!(refs[0].raw, "@file:src/main.rs");
    }

    #[test]
    fn test_parse_symbol_reference() {
        let refs = parse_references("请查看 @symbol:my_function 的定义");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].ref_type, ReferenceType::Symbol);
        assert_eq!(refs[0].target, "my_function");
        assert_eq!(refs[0].raw, "@symbol:my_function");
    }

    #[test]
    fn test_parse_docs_reference() {
        let refs = parse_references("搜索文档 @docs:authentication");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].ref_type, ReferenceType::Docs);
        assert_eq!(refs[0].target, "authentication");
    }

    #[test]
    fn test_parse_multiple_references() {
        let refs = parse_references(
            "查看 @file:src/main.rs 和 @symbol:my_func 以及 @docs:auth",
        );
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].ref_type, ReferenceType::File);
        assert_eq!(refs[1].ref_type, ReferenceType::Symbol);
        assert_eq!(refs[2].ref_type, ReferenceType::Docs);
    }

    #[test]
    fn test_parse_no_references_in_code_block() {
        // 围栏代码块中的 @ 不应被解析
        let text = "请查看 @file:src/main.rs\n\n```\n@file:ignored.rs\n@symbol:ignored\n```\n\n正文 @docs:real";
        let refs = parse_references(text);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].target, "src/main.rs");
        assert_eq!(refs[1].target, "real");
    }

    #[test]
    fn test_parse_no_references_in_inline_code() {
        // 行内代码中的 @ 不应被解析
        let text = "请查看 @file:src/main.rs 和 `@file:ignored.rs`";
        let refs = parse_references(text);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].target, "src/main.rs");
    }

    #[test]
    fn test_parse_url_reference() {
        let refs = parse_references("参考 @url:https://example.com/docs");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].ref_type, ReferenceType::Url);
        assert_eq!(refs[0].target, "https://example.com/docs");
    }

    #[test]
    fn test_parse_edge_cases() {
        // 空字符串
        assert!(parse_references("").is_empty());
        // 只有 @
        assert!(parse_references("@").is_empty());
        // @file: 后无路径（紧跟空格）
        assert!(parse_references("@file: nope").is_empty());
        // @file: 在行末无路径
        assert!(parse_references("@file:").is_empty());
        // 邮箱中的 @ 不被误匹配
        assert!(parse_references("联系 user@example.com").is_empty());
        // 未知类型不被匹配
        assert!(parse_references("@unknown:foo").is_empty());
    }

    #[tokio::test]
    async fn test_expand_file_reference_nonexistent() {
        let reference = ContextReference {
            ref_type: ReferenceType::File,
            target: "/nonexistent/path/to/file.rs".to_string(),
            raw: "@file:/nonexistent/path/to/file.rs".to_string(),
        };
        let result = expand_reference(&reference, "/tmp").await;
        assert!(!result.success);
        assert!(result.error.is_some());
        assert!(result.error.as_ref().unwrap().contains("读取文件"));
        assert_eq!(result.estimated_tokens, 0);
    }

    #[tokio::test]
    async fn test_expand_file_reference_success() {
        // 使用 tempfile 创建临时文件
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("test_file.rs");
        let file_content = "fn main() {\n    println!(\"hello\");\n}\n";
        std::fs::write(&file_path, file_content).unwrap();

        let reference = ContextReference {
            ref_type: ReferenceType::File,
            target: file_path.to_string_lossy().to_string(),
            raw: format!("@file:{}", file_path.display()),
        };
        let result = expand_reference(&reference, "/tmp").await;
        assert!(result.success);
        assert!(result.content.contains("fn main()"));
        assert!(result.content.contains("println!"));
        assert!(result.estimated_tokens > 0);
    }

    #[tokio::test]
    async fn test_expand_file_reference_relative_path() {
        // 测试相对路径基于工作目录解析
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("relative.rs");
        let file_content = "pub fn hello() -> u32 { 42 }";
        std::fs::write(&file_path, file_content).unwrap();

        let reference = ContextReference {
            ref_type: ReferenceType::File,
            target: "relative.rs".to_string(),
            raw: "@file:relative.rs".to_string(),
        };
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let result = expand_reference(&reference, &working_dir).await;
        assert!(result.success);
        assert!(result.content.contains("pub fn hello"));
    }

    #[tokio::test]
    async fn test_expand_url_reference() {
        let reference = ContextReference {
            ref_type: ReferenceType::Url,
            target: "https://example.com".to_string(),
            raw: "@url:https://example.com".to_string(),
        };
        let result = expand_reference(&reference, "/tmp").await;
        assert!(result.success);
        assert!(result.content.contains("https://example.com"));
        assert!(result.content.contains("web_fetch"));
        assert!(result.estimated_tokens > 0);
    }

    #[tokio::test]
    async fn test_expand_symbol_reference_found() {
        // 创建临时目录并写入包含符号定义的源文件
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("mod.rs");
        let content = "// 前置注释\npub fn my_special_func(x: i32) -> i32 {\n    x + 1\n}\n// 后置注释\n";
        std::fs::write(&file_path, content).unwrap();

        let reference = ContextReference {
            ref_type: ReferenceType::Symbol,
            target: "my_special_func".to_string(),
            raw: "@symbol:my_special_func".to_string(),
        };
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let result = expand_reference(&reference, &working_dir).await;
        assert!(result.success);
        assert!(result.content.contains("my_special_func"));
        assert!(result.content.contains("pub fn"));
    }

    #[tokio::test]
    async fn test_expand_symbol_reference_not_found() {
        let reference = ContextReference {
            ref_type: ReferenceType::Symbol,
            target: "nonexistent_symbol_xyz".to_string(),
            raw: "@symbol:nonexistent_symbol_xyz".to_string(),
        };
        let result = expand_reference(&reference, "/tmp").await;
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("未找到符号"));
    }

    #[tokio::test]
    async fn test_expand_docs_reference_found() {
        // 创建临时目录并写入 Markdown 文件
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("README.md");
        let content =
            "# 项目说明\n\n## 认证\n\n这里介绍 authentication 流程。\n\n## 其他\n\n无关内容";
        std::fs::write(&file_path, content).unwrap();

        let reference = ContextReference {
            ref_type: ReferenceType::Docs,
            target: "authentication".to_string(),
            raw: "@docs:authentication".to_string(),
        };
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let result = expand_reference(&reference, &working_dir).await;
        assert!(result.success);
        assert!(result.content.contains("authentication"));
    }

    #[tokio::test]
    async fn test_expand_docs_reference_not_found() {
        let reference = ContextReference {
            ref_type: ReferenceType::Docs,
            target: "nonexistent_keyword_xyz".to_string(),
            raw: "@docs:nonexistent_keyword_xyz".to_string(),
        };
        let result = expand_reference(&reference, "/tmp").await;
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("未找到文档"));
    }

    #[tokio::test]
    async fn test_expand_references_in_text() {
        // 完整展开流程：文本中包含文件引用
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("hello.rs");
        std::fs::write(&file_path, "fn hello() {}\n").unwrap();

        let text = format!(
            "请查看这个文件 @file:{}",
            file_path.to_string_lossy()
        );
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let (expanded, refs) = expand_references_in_text(&text, &working_dir).await;

        // 应该解析出 1 个引用
        assert_eq!(refs.len(), 1);
        assert!(refs[0].success);

        // 展开后的文本应包含原始消息和引用上下文
        assert!(expanded.contains("请查看这个文件"));
        assert!(expanded.contains("--- 引用上下文 ---"));
        assert!(expanded.contains("[文件:"));
        assert!(expanded.contains("fn hello()"));
    }

    #[tokio::test]
    async fn test_expand_references_in_text_no_references() {
        // 无引用时直接返回原文
        let text = "这是一条普通消息，没有引用";
        let (expanded, refs) = expand_references_in_text(text, "/tmp").await;
        assert!(refs.is_empty());
        assert_eq!(expanded, text);
    }

    #[tokio::test]
    async fn test_expand_references_in_text_multiple() {
        // 多个引用同时展开
        let temp_dir = tempfile::tempdir().unwrap();
        let file1 = temp_dir.path().join("a.rs");
        std::fs::write(&file1, "fn a() {}\n").unwrap();
        let file2 = temp_dir.path().join("b.rs");
        std::fs::write(&file2, "fn b() {}\n").unwrap();

        let text = format!(
            "查看 @file:{} 和 @file:{}",
            file1.to_string_lossy(),
            file2.to_string_lossy()
        );
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let (expanded, refs) = expand_references_in_text(&text, &working_dir).await;

        assert_eq!(refs.len(), 2);
        assert!(refs[0].success);
        assert!(refs[1].success);
        assert!(expanded.contains("fn a()"));
        assert!(expanded.contains("fn b()"));
    }

    #[tokio::test]
    async fn test_expand_references_in_text_with_failure() {
        // 混合成功和失败的引用
        let temp_dir = tempfile::tempdir().unwrap();
        let file1 = temp_dir.path().join("exists.rs");
        std::fs::write(&file1, "fn exists() {}\n").unwrap();

        let text = format!(
            "查看 @file:{} 和 @file:/nonexistent/missing.rs",
            file1.to_string_lossy()
        );
        let working_dir = temp_dir.path().to_string_lossy().to_string();
        let (expanded, refs) = expand_references_in_text(&text, &working_dir).await;

        assert_eq!(refs.len(), 2);
        assert!(refs[0].success);
        assert!(!refs[1].success);
        // 展开后的文本应包含成功的内容和失败的提示
        assert!(expanded.contains("fn exists()"));
        assert!(expanded.contains("[展开失败:"));
    }

    #[test]
    fn test_safe_truncate() {
        // ASCII 文本截断
        let s = "abcdefghij";
        assert_eq!(safe_truncate(s, 5), "abcde");

        // 不需要截断
        assert_eq!(safe_truncate(s, 100), "abcdefghij");

        // UTF-8 字符边界安全（不在多字节字符中间截断）
        let s = "你好世界你好世界"; // 每个汉字 3 字节
        let truncated = safe_truncate(s, 7); // 7 在第二个字符中间
        assert_eq!(truncated, "你好"); // 应截断到 6 字节（2 个汉字）
    }

    #[test]
    fn test_is_word_boundary_match() {
        assert!(is_word_boundary_match("fn my_func() {}", "my_func"));
        assert!(is_word_boundary_match("pub fn my_func() -> i32", "my_func"));
        assert!(!is_word_boundary_match("fn my_func_extended() {}", "my_func"));
        assert!(!is_word_boundary_match("fnxmy_func() {}", "my_func"));
    }

    #[test]
    fn test_strip_inline_code() {
        // 行内代码内容被替换为空格
        let result = strip_inline_code("text `@file:ignored.rs` more");
        assert!(!result.contains("@file:ignored.rs"));
        assert!(result.contains("text"));
        assert!(result.contains("more"));
    }

    #[test]
    fn test_parse_tilde_code_block() {
        // ~~~ 围栏代码块中的 @ 不应被解析
        let text = "正文 @file:real.rs\n\n~~~\n@file:ignored.rs\n~~~\n";
        let refs = parse_references(text);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].target, "real.rs");
    }
}
