// =============================================================================
// CnCoder Tools - API 文档生成工具
// =============================================================================
// 借鉴 jcode-doc 的 API 文档生成能力，从代码中提取函数、结构体、接口等定义，
// 生成 Markdown 格式的 API 文档。
//
// 核心能力：
// 1. 多语言符号提取（Rust、Python、JavaScript/TypeScript、Go）
// 2. 文档注释提取（Rust `///`、Python docstring、JS JSDoc、Go 注释）
// 3. Markdown 格式化输出
// 4. 递归目录扫描
// 5. 可配置输出选项（包含私有 API、递归子目录等）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// =============================================================================
// 类型定义
// =============================================================================

/// 支持的语言
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocLanguage {
    /// Rust
    Rust,
    /// Python
    Python,
    /// JavaScript
    JavaScript,
    /// TypeScript
    TypeScript,
    /// Go
    Go,
}

impl DocLanguage {
    /// 从字符串解析语言
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "rust" => Some(DocLanguage::Rust),
            "python" => Some(DocLanguage::Python),
            "javascript" | "js" => Some(DocLanguage::JavaScript),
            "typescript" | "ts" => Some(DocLanguage::TypeScript),
            "go" | "golang" => Some(DocLanguage::Go),
            _ => None,
        }
    }

    /// 获取语言名称
    pub fn as_str(&self) -> &'static str {
        match self {
            DocLanguage::Rust => "rust",
            DocLanguage::Python => "python",
            DocLanguage::JavaScript => "javascript",
            DocLanguage::TypeScript => "typescript",
            DocLanguage::Go => "go",
        }
    }

    /// 获取文件扩展名列表
    pub fn extensions(&self) -> &'static [&'static str] {
        match self {
            DocLanguage::Rust => &["rs"],
            DocLanguage::Python => &["py"],
            DocLanguage::JavaScript => &["js", "jsx", "mjs"],
            DocLanguage::TypeScript => &["ts", "tsx"],
            DocLanguage::Go => &["go"],
        }
    }
}

/// 符号类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SymbolKind {
    /// 函数
    Function,
    /// 结构体
    Struct,
    /// 枚举
    Enum,
    /// Trait / 接口
    Trait,
    /// 模块
    Module,
    /// 类
    Class,
    /// 类型别名
    TypeAlias,
    /// 常量
    Constant,
    /// 接口（TypeScript）
    Interface,
    /// 实现块
    Impl,
}

impl SymbolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Module => "module",
            SymbolKind::Class => "class",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Constant => "constant",
            SymbolKind::Interface => "interface",
            SymbolKind::Impl => "impl",
        }
    }
}

/// API 符号（从代码中提取的一个定义）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSymbol {
    /// 符号名称
    pub name: String,
    /// 符号类型
    pub kind: SymbolKind,
    /// 完整签名
    pub signature: String,
    /// 文档注释
    pub docstring: Option<String>,
    /// 可见性（如 "pub"、"exported" 等）
    pub visibility: Option<String>,
    /// 所在行号
    pub line: usize,
    /// 所在文件路径
    pub file_path: Option<String>,
    /// 参数列表（函数）
    pub params: Vec<ApiParam>,
    /// 返回类型（函数）
    pub return_type: Option<String>,
    /// 字段列表（结构体/类）
    pub fields: Vec<ApiField>,
    /// 枚举变体列表
    pub variants: Vec<String>,
    /// 是否为异步函数
    pub is_async: bool,
    /// 父级符号名称（如 impl 块的类型名）
    pub parent: Option<String>,
}

/// API 参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiParam {
    pub name: String,
    pub type_name: Option<String>,
    pub default_value: Option<String>,
    pub description: Option<String>,
}

/// API 字段（结构体/类成员）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiField {
    pub name: String,
    pub type_name: Option<String>,
    pub visibility: Option<String>,
    pub description: Option<String>,
}

/// API 文档生成配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiDocConfig {
    /// 目标语言（auto 自动检测）
    #[serde(default = "default_auto")]
    pub language: String,
    /// 输出格式（目前仅支持 "markdown"）
    #[serde(default = "default_format")]
    pub output_format: String,
    /// 是否包含私有 API
    #[serde(default)]
    pub include_private: bool,
    /// 是否递归扫描子目录
    #[serde(default = "default_true")]
    pub recursive: bool,
    /// 是否包含文档注释
    #[serde(default = "default_true")]
    pub include_docstrings: bool,
    /// 是否包含类型信息
    #[serde(default = "default_true")]
    pub include_types: bool,
    /// 是否生成目录（Table of Contents）
    #[serde(default = "default_true")]
    pub generate_toc: bool,
    /// 文件扩展名过滤（空表示使用语言默认扩展名）
    #[serde(default)]
    pub file_extensions: Vec<String>,
}

fn default_auto() -> String {
    "auto".to_string()
}
fn default_format() -> String {
    "markdown".to_string()
}
fn default_true() -> bool {
    true
}

impl Default for ApiDocConfig {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            output_format: "markdown".to_string(),
            include_private: false,
            recursive: true,
            include_docstrings: true,
            include_types: true,
            generate_toc: true,
            file_extensions: Vec::new(),
        }
    }
}

/// API 文档生成结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiDocResult {
    /// 生成的 Markdown 文档
    pub markdown: String,
    /// 提取的符号总数
    pub symbol_count: usize,
    /// 处理的文件数
    pub file_count: usize,
    /// 语言
    pub language: String,
    /// 所有提取的符号
    pub symbols: Vec<ApiSymbol>,
}

// =============================================================================
// ApiDocGenerator
// =============================================================================

/// API 文档生成器
///
/// 从源代码文件或目录中提取 API 符号并生成 Markdown 格式的文档。
///
/// # 示例
/// ```ignore
/// use cncoder_tools::api_doc::{ApiDocGenerator, ApiDocConfig};
/// use std::path::Path;
///
/// let config = ApiDocConfig::default();
/// let generator = ApiDocGenerator::new(config);
/// let result = generator.generate_docs(Path::new("src/main.rs"), Some("rust")).unwrap();
/// println!("{}", result.markdown);
/// ```
#[derive(Debug, Clone)]
pub struct ApiDocGenerator {
    pub config: ApiDocConfig,
}

impl ApiDocGenerator {
    /// 创建新的文档生成器
    pub fn new(config: ApiDocConfig) -> Self {
        Self { config }
    }

    /// 从文件或目录生成 API 文档
    ///
    /// # 参数
    /// - `path`: 文件或目录路径
    /// - `language`: 语言（None 则自动检测）
    ///
    /// # 返回
    /// `ApiDocResult` 包含 Markdown 文档和提取的符号
    pub fn generate_docs(
        &self,
        path: &Path,
        language: Option<&str>,
    ) -> Result<ApiDocResult, String> {
        let lang = self.resolve_language(path, language)?;
        let mut all_symbols: Vec<ApiSymbol> = Vec::new();
        let mut file_count = 0;

        if path.is_dir() {
            let mut files = self.collect_source_files(path, &lang)?;
            // 按文件名排序，保证输出稳定
            files.sort();
            for file in &files {
                let content = std::fs::read_to_string(file)
                    .map_err(|e| format!("读取文件 {} 失败: {}", file.display(), e))?;
                let mut symbols = extract_symbols(&content, &lang, self.config.include_private);
                for sym in &mut symbols {
                    sym.file_path = Some(file.to_string_lossy().to_string());
                }
                all_symbols.extend(symbols);
                file_count += 1;
            }
        } else if path.is_file() {
            let content = std::fs::read_to_string(path)
                .map_err(|e| format!("读取文件 {} 失败: {}", path.display(), e))?;
            let mut symbols = extract_symbols(&content, &lang, self.config.include_private);
            for sym in &mut symbols {
                sym.file_path = Some(path.to_string_lossy().to_string());
            }
            all_symbols = symbols;
            file_count = 1;
        } else {
            return Err(format!("路径不存在: {}", path.display()));
        }

        if !self.config.include_docstrings {
            for sym in &mut all_symbols {
                sym.docstring = None;
            }
        }

        let markdown = format_doc(&all_symbols, &lang, &self.config);
        let symbol_count = all_symbols.len();

        Ok(ApiDocResult {
            markdown,
            symbol_count,
            file_count,
            language: lang.as_str().to_string(),
            symbols: all_symbols,
        })
    }

    /// 解析语言（自动检测或使用指定语言）
    fn resolve_language(&self, path: &Path, language: Option<&str>) -> Result<DocLanguage, String> {
        if let Some(lang) = language {
            if lang != "auto" {
                return DocLanguage::from_str(lang)
                    .ok_or_else(|| format!("不支持的语言: {}", lang));
            }
        }
        if self.config.language != "auto" {
            return DocLanguage::from_str(&self.config.language)
                .ok_or_else(|| format!("不支持的语言: {}", self.config.language));
        }
        detect_language_from_path(path).ok_or_else(|| {
            format!(
                "无法自动检测语言，请指定 language 参数。路径: {}",
                path.display()
            )
        })
    }

    /// 递归收集源文件
    fn collect_source_files(&self, dir: &Path, lang: &DocLanguage) -> Result<Vec<PathBuf>, String> {
        let mut files = Vec::new();
        let extensions: Vec<&str> = if self.config.file_extensions.is_empty() {
            lang.extensions().to_vec()
        } else {
            self.config
                .file_extensions
                .iter()
                .map(|s| s.as_str())
                .collect()
        };

        self.collect_files_recursive(dir, &extensions, &mut files)
            .map_err(|e| format!("扫描目录失败: {}", e))?;
        Ok(files)
    }

    fn collect_files_recursive(
        &self,
        dir: &Path,
        extensions: &[&str],
        files: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("读取目录 {} 失败: {}", dir.display(), e))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("读取目录项失败: {}", e))?;
            let path = entry.path();

            if path.is_dir() {
                let dir_name = path.file_name().unwrap_or_default().to_string_lossy();
                // 跳过隐藏目录和常见非源码目录
                if dir_name.starts_with('.') || dir_name == "node_modules" || dir_name == "target" {
                    continue;
                }
                if self.config.recursive {
                    self.collect_files_recursive(&path, extensions, files)?;
                }
            } else if path.is_file() {
                if let Some(ext) = path.extension() {
                    let ext_str = ext.to_string_lossy();
                    if extensions.contains(&ext_str.as_ref()) {
                        files.push(path);
                    }
                }
            }
        }
        Ok(())
    }
}

// =============================================================================
// 语言检测
// =============================================================================

/// 根据文件扩展名检测语言
pub fn detect_language_from_path(path: &Path) -> Option<DocLanguage> {
    let ext = path.extension()?.to_str()?;
    match ext {
        "rs" => Some(DocLanguage::Rust),
        "py" => Some(DocLanguage::Python),
        "js" | "jsx" | "mjs" => Some(DocLanguage::JavaScript),
        "ts" | "tsx" => Some(DocLanguage::TypeScript),
        "go" => Some(DocLanguage::Go),
        _ => None,
    }
}

// =============================================================================
// 符号提取
// =============================================================================

/// 从源代码中提取 API 符号
pub fn extract_symbols(
    source: &str,
    language: &DocLanguage,
    include_private: bool,
) -> Vec<ApiSymbol> {
    match language {
        DocLanguage::Rust => extract_rust_symbols(source, include_private),
        DocLanguage::Python => extract_python_symbols(source, include_private),
        DocLanguage::JavaScript | DocLanguage::TypeScript => {
            extract_js_ts_symbols(source, include_private)
        }
        DocLanguage::Go => extract_go_symbols(source, include_private),
    }
}

// =============================================================================
// Rust 符号提取
// =============================================================================

/// 提取 Rust 符号
fn extract_rust_symbols(source: &str, include_private: bool) -> Vec<ApiSymbol> {
    let mut symbols = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    // 匹配 pub fn / fn、pub struct、pub enum、pub trait、pub mod、pub type、pub const
    let fn_re = regex::Regex::new(
        r#"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:"[^"]*"\s+)?)?fn\s+(\w+)\s*(?:<[^>]*>)?\s*\(([^)]*)\)(?:\s*->\s*([^{]+?))?\s*(?:\{|$)"#
    ).unwrap();
    let struct_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?struct\s+(\w+)\s*(?:<[^>]*>)?\s*(?:\(([^)]*)\)|(\{[^}]*\}))?"
    ).unwrap();
    let enum_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?enum\s+(\w+)\s*(?:<[^>]*>)?",
    )
    .unwrap();
    let trait_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?(?:unsafe\s+)?trait\s+(\w+)\s*(?:<[^>]*>)?"
    ).unwrap();
    let mod_re =
        regex::Regex::new(r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?mod\s+(\w+)\s*;")
            .unwrap();
    let type_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?type\s+(\w+)\s*(?:<[^>]*>)?\s*=\s*(.+);"
    ).unwrap();
    let const_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?const\s+(\w+)\s*:\s*(.+?)\s*=\s*(.+);",
    )
    .unwrap();
    let impl_re = regex::Regex::new(
        r"^\s*impl\s*(?:<[^>]*>)?\s*(\w+(?:\s*<[^>]*>)?)\s*(?:for\s+(\w+(?:\s*<[^>]*>)?))?",
    )
    .unwrap();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // 提取文档注释
        let docstring = if i > 0 {
            extract_rust_docstring(&lines, i)
        } else {
            None
        };

        // 尝试匹配函数
        if let Some(caps) = fn_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let params_str = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(4).map(|m| m.as_str().trim().to_string());
            let is_async = line.trim().contains("async fn");

            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));
            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            let params = parse_rust_params(params_str);
            let signature = build_clean_signature(&lines, i, '{');

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Function,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params,
                return_type,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配结构体
        if let Some(caps) = struct_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            // 提取字段
            let fields = if line.contains('{') {
                extract_rust_struct_fields(&lines, i)
            } else {
                Vec::new()
            };

            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Struct,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields,
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配枚举
        if let Some(caps) = enum_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            let variants = extract_rust_enum_variants(&lines, i, &name);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Enum,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants,
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配 trait
        if let Some(caps) = trait_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Trait,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配模块
        if let Some(caps) = mod_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Module,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配类型别名
        if let Some(caps) = type_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::TypeAlias,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配常量
        if let Some(caps) = const_re.captures(line) {
            let name = caps.get(2).unwrap().as_str().to_string();
            let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
            let is_pub = visibility.as_deref().is_some_and(|v| v.starts_with("pub"));

            if !include_private && !is_pub {
                i += 1;
                continue;
            }

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Constant,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 尝试匹配 impl 块
        if let Some(caps) = impl_re.captures(line) {
            let type_name = caps.get(1).unwrap().as_str().trim().to_string();

            symbols.push(ApiSymbol {
                name: format!("impl {}", type_name),
                kind: SymbolKind::Impl,
                signature: line.trim().to_string(),
                docstring: None,
                visibility: None,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: Some(type_name),
            });
        }

        i += 1;
    }

    symbols
}

/// 提取 Rust 文档注释（/// 或 //!）
fn extract_rust_docstring(lines: &[&str], current_line: usize) -> Option<String> {
    let mut doc_lines = Vec::new();
    let mut i = current_line;
    // 检查当前行之上是否有文档注释
    while i > 0 {
        i -= 1;
        let prev = lines[i].trim();
        if prev.starts_with("///") {
            let content = prev.strip_prefix("///").unwrap_or(prev).trim();
            doc_lines.push(content);
        } else if prev.starts_with("//!") {
            let content = prev.strip_prefix("//!").unwrap_or(prev).trim();
            doc_lines.push(content);
        } else if prev.starts_with("#[") {
            // 跳过属性宏
            continue;
        } else {
            break;
        }
    }
    if doc_lines.is_empty() {
        return None;
    }
    doc_lines.reverse();
    Some(doc_lines.join("\n"))
}

/// 提取 Rust 结构体字段
fn extract_rust_struct_fields(lines: &[&str], start_line: usize) -> Vec<ApiField> {
    let mut fields = Vec::new();
    let mut i = start_line;
    let mut depth = 0;
    let mut in_block = false;
    let field_re = regex::Regex::new(
        r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?(\w+)\s*:\s*(.+?)(?:,|\s*$)",
    )
    .unwrap();

    while i < lines.len() {
        let line = lines[i];
        for ch in line.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    in_block = true;
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 && in_block {
                        return fields;
                    }
                }
                _ => {}
            }
        }

        if in_block && depth > 0 {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("//") && !trimmed.starts_with("/*") {
                if let Some(caps) = field_re.captures(trimmed) {
                    let name = caps.get(2).unwrap().as_str().to_string();
                    let type_name = caps
                        .get(3)
                        .map(|m| m.as_str().trim().trim_end_matches(',').to_string());
                    let visibility = caps.get(1).map(|m| m.as_str().trim().to_string());
                    fields.push(ApiField {
                        name,
                        type_name,
                        visibility,
                        description: None,
                    });
                }
            }
        }

        if depth == 0 && in_block {
            break;
        }
        i += 1;
    }
    fields
}

/// 提取 Rust 枚举变体
fn extract_rust_enum_variants(lines: &[&str], start_line: usize, _enum_name: &str) -> Vec<String> {
    let mut variants = Vec::new();
    let mut i = start_line;
    let mut depth = 0;
    let mut in_block = false;
    let variant_re = regex::Regex::new(r"^\s*(\w+)\s*(?:\(([^)]*)\)|\{[^}]*\}|=.+)?,?").unwrap();

    while i < lines.len() {
        let line = lines[i];
        for ch in line.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    in_block = true;
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 && in_block {
                        return variants;
                    }
                }
                _ => {}
            }
        }

        if in_block && depth > 0 {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("//") && !trimmed.starts_with("/*") {
                if let Some(caps) = variant_re.captures(trimmed) {
                    variants.push(caps.get(1).unwrap().as_str().to_string());
                }
            }
        }

        if depth == 0 && in_block {
            break;
        }
        i += 1;
    }
    variants
}

/// 解析 Rust 参数
fn parse_rust_params(params_str: &str) -> Vec<ApiParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() || p == "self" || p == "&self" || p == "&mut self" {
                return None;
            }
            let parts: Vec<&str> = p.splitn(2, ':').collect();
            let name = parts[0].trim().trim_start_matches("mut ").to_string();
            let type_name = parts.get(1).map(|t| t.trim().to_string());
            Some(ApiParam {
                name,
                type_name,
                default_value: None,
                description: None,
            })
        })
        .collect()
}

// =============================================================================
// Python 符号提取
// =============================================================================

/// 提取 Python 符号
fn extract_python_symbols(source: &str, include_private: bool) -> Vec<ApiSymbol> {
    let mut symbols = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    let fn_re =
        regex::Regex::new(r"^\s*(?:async\s+)?def\s+(\w+)\s*\(([^)]*)\)(?:\s*->\s*([^:]+))?\s*:")
            .unwrap();
    let class_re = regex::Regex::new(r"^\s*class\s+(\w+)\s*(?:\(([^)]*)\))?\s*:").unwrap();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // 提取 docstring
        let docstring = if i > 0 {
            extract_python_docstring(&lines, i)
        } else {
            None
        };

        // 匹配函数
        if let Some(caps) = fn_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let is_private = name.starts_with('_') && !name.starts_with("__");
            if !include_private && is_private {
                i += 1;
                continue;
            }

            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(3).map(|m| m.as_str().trim().to_string());
            let is_async = line.trim().starts_with("async def");

            let params = parse_python_params(params_str);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Function,
                signature,
                docstring,
                visibility: None,
                line: i + 1,
                file_path: None,
                params,
                return_type,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 匹配类
        if let Some(caps) = class_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let is_private = name.starts_with('_') && !name.starts_with("__");
            if !include_private && is_private {
                i += 1;
                continue;
            }

            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Class,
                signature,
                docstring,
                visibility: None,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
        }

        i += 1;
    }

    symbols
}

/// 提取 Python docstring
fn extract_python_docstring(lines: &[&str], current_line: usize) -> Option<String> {
    if current_line >= lines.len() {
        return None;
    }
    // 检查下一行起的函数体是否包含 docstring
    let mut i = current_line + 1;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
            let mut doc_lines = Vec::new();
            let quote = if trimmed.starts_with("\"\"\"") {
                "\"\"\""
            } else {
                "'''"
            };
            let first = trimmed.strip_prefix(quote).unwrap_or(trimmed).trim();
            if !first.is_empty() {
                doc_lines.push(first);
            }
            i += 1;
            while i < lines.len() {
                let inner = lines[i].trim();
                if inner.ends_with(quote) {
                    let last = inner.strip_suffix(quote).unwrap_or(inner).trim();
                    if !last.is_empty() {
                        doc_lines.push(last);
                    }
                    break;
                }
                doc_lines.push(inner);
                i += 1;
            }
            return if doc_lines.is_empty() {
                None
            } else {
                Some(doc_lines.join("\n"))
            };
        }
        break;
    }
    None
}

/// 解析 Python 参数
fn parse_python_params(params_str: &str) -> Vec<ApiParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() || p == "self" || p == "cls" {
                return None;
            }
            if let Some(eq_pos) = p.find('=') {
                let before = p[..eq_pos].trim();
                let name = before
                    .split(':')
                    .next()
                    .unwrap_or(before)
                    .trim()
                    .to_string();
                let type_name = before.split(':').nth(1).map(|s| s.trim().to_string());
                let default_value = Some(p[eq_pos + 1..].trim().to_string());
                Some(ApiParam {
                    name,
                    type_name,
                    default_value,
                    description: None,
                })
            } else {
                let parts: Vec<&str> = p.splitn(2, ':').collect();
                let name = parts[0].trim().to_string();
                let type_name = parts.get(1).map(|t| t.trim().to_string());
                Some(ApiParam {
                    name,
                    type_name,
                    default_value: None,
                    description: None,
                })
            }
        })
        .collect()
}

// =============================================================================
// JavaScript/TypeScript 符号提取
// =============================================================================

/// 提取 JavaScript/TypeScript 符号
fn extract_js_ts_symbols(source: &str, include_private: bool) -> Vec<ApiSymbol> {
    let mut symbols = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    // 函数声明: function foo() / export function foo()
    let fn_re = regex::Regex::new(
        r"^\s*(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s+(\w+)\s*(?:<[^>]*>)?\s*\(([^)]*)\)(?:\s*:\s*([^{=]+))?"
    ).unwrap();
    // 箭头函数: const foo = () => / export const foo = ()
    let arrow_re = regex::Regex::new(
        r"^\s*(?:export\s+(?:default\s+)?)?(?:const|let|var)\s+(\w+)\s*(?:<[^>]*>)?\s*=\s*(?:async\s+)?\s*\(([^)]*)\)\s*(?::\s*([^=]+))?\s*=>"
    ).unwrap();
    // 类声明: class Foo / export class Foo
    let class_re = regex::Regex::new(
        r"^\s*(?:export\s+(?:default\s+)?)?(?:abstract\s+)?class\s+(\w+)\s*(?:extends\s+(\w+(?:\s*<[^>]*>)?))?\s*(?:implements\s+(.+?))?\s*\{"
    ).unwrap();
    // 接口声明 (TS): interface Foo / export interface Foo
    let interface_re = regex::Regex::new(
        r"^\s*(?:export\s+(?:default\s+)?)?interface\s+(\w+)\s*(?:extends\s+(.+?))?\s*\{",
    )
    .unwrap();
    // 类型别名 (TS): type Foo = / export type Foo =
    let type_re = regex::Regex::new(
        r"^\s*(?:export\s+(?:default\s+)?)?type\s+(\w+)\s*(?:<[^>]*>)?\s*=\s*(.+?);?",
    )
    .unwrap();
    // 枚举 (TS): enum Foo / export enum Foo
    let ts_enum_re =
        regex::Regex::new(r"^\s*(?:export\s+(?:default\s+)?)?enum\s+(\w+)\s*\{").unwrap();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // 提取 JSDoc
        let docstring = if i > 0 {
            extract_jsdoc(&lines, i)
        } else {
            None
        };

        // 函数声明
        if let Some(caps) = fn_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            if !include_private && name.starts_with('_') {
                i += 1;
                continue;
            }
            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(3).map(|m| m.as_str().trim().to_string());
            let is_async = line.contains("async");
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            let params = parse_js_params(params_str);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Function,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params,
                return_type,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 箭头函数
        if let Some(caps) = arrow_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            if !include_private && name.starts_with('_') {
                i += 1;
                continue;
            }
            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(3).map(|m| m.as_str().trim().to_string());
            let is_async = line.contains("async");
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            let params = parse_js_params(params_str);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Function,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params,
                return_type,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 类
        if let Some(caps) = class_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            if !include_private && name.starts_with('_') {
                i += 1;
                continue;
            }
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            // 提取类字段
            let fields = extract_js_class_fields(&lines, i);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Class,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields,
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 接口
        if let Some(caps) = interface_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Interface,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 类型别名
        if let Some(caps) = type_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            if !include_private && name.starts_with('_') {
                i += 1;
                continue;
            }
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::TypeAlias,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // TS 枚举
        if let Some(caps) = ts_enum_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let visibility = if line.contains("export") {
                Some("export".to_string())
            } else {
                None
            };

            let variants = extract_ts_enum_variants(&lines, i);
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Enum,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants,
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        i += 1;
    }

    symbols
}

/// 提取 JSDoc 注释
fn extract_jsdoc(lines: &[&str], current_line: usize) -> Option<String> {
    let mut doc_lines = Vec::new();
    let mut i = current_line;
    while i > 0 {
        i -= 1;
        let prev = lines[i].trim();
        if prev == "*/" || prev.ends_with("*/") {
            // 找到 JSDoc 结束标记
            let mut j = i;
            loop {
                if j == 0 {
                    break;
                }
                j -= 1;
                let inner = lines[j].trim();
                if inner.starts_with("/**") || inner == "/**" {
                    // 收集内容
                    let content = inner.strip_prefix("/**").unwrap_or(inner).trim();
                    if !content.is_empty() {
                        doc_lines.push(content);
                    }
                    for line in lines.iter().take(i).skip(j + 1) {
                        let mid = line.trim();
                        let cleaned = mid.trim_start_matches('*').trim();
                        if !cleaned.is_empty() {
                            doc_lines.push(cleaned);
                        }
                    }
                    return if doc_lines.is_empty() {
                        None
                    } else {
                        Some(doc_lines.join("\n"))
                    };
                }
            }
            break;
        }
        if prev.starts_with("//") {
            let content = prev.trim_start_matches("//").trim();
            doc_lines.push(content);
        } else {
            break;
        }
    }
    if doc_lines.is_empty() {
        return None;
    }
    doc_lines.reverse();
    Some(doc_lines.join("\n"))
}

/// 提取 JS/TS 类字段
fn extract_js_class_fields(lines: &[&str], start_line: usize) -> Vec<ApiField> {
    let mut fields = Vec::new();
    let mut i = start_line + 1;
    let mut depth = 1;
    let field_re = regex::Regex::new(
        r"^\s*(?:public|private|protected|readonly|static)?\s*(?:public|private|protected|readonly|static)?\s*(\w+)\s*(?::\s*(.+?))?\s*(?:=\s*(.+?))?\s*[;,]?\s*$"
    ).unwrap();

    while i < lines.len() {
        let line = lines[i];
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return fields;
                    }
                }
                _ => {}
            }
        }

        if depth == 1 {
            let trimmed = line.trim();
            if let Some(caps) = field_re.captures(trimmed) {
                let name = caps.get(1).unwrap().as_str().to_string();
                // 跳过 constructor 和方法
                if name == "constructor" || trimmed.contains('(') {
                    i += 1;
                    continue;
                }
                let type_name = caps.get(2).map(|m| m.as_str().trim().to_string());
                let visibility = if trimmed.starts_with("private") {
                    Some("private".to_string())
                } else if trimmed.starts_with("protected") {
                    Some("protected".to_string())
                } else if trimmed.starts_with("public") {
                    Some("public".to_string())
                } else {
                    None
                };
                fields.push(ApiField {
                    name,
                    type_name,
                    visibility,
                    description: None,
                });
            }
        }

        i += 1;
    }
    fields
}

/// 提取 TS 枚举变体
fn extract_ts_enum_variants(lines: &[&str], start_line: usize) -> Vec<String> {
    let mut variants = Vec::new();
    let mut i = start_line + 1;
    let mut depth = 1;
    let variant_re = regex::Regex::new(r"^\s*(\w+)\s*(?:=\s*(.+?))?,?\s*$").unwrap();

    while i < lines.len() {
        let line = lines[i];
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return variants;
                    }
                }
                _ => {}
            }
        }

        if depth == 1 {
            let trimmed = line.trim();
            if let Some(caps) = variant_re.captures(trimmed) {
                variants.push(caps.get(1).unwrap().as_str().to_string());
            }
        }
        i += 1;
    }
    variants
}

/// 解析 JS/TS 参数
fn parse_js_params(params_str: &str) -> Vec<ApiParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            if let Some(eq_pos) = p.find('=') {
                let before = p[..eq_pos].trim();
                let name = before
                    .split(':')
                    .next()
                    .unwrap_or(before)
                    .trim()
                    .to_string();
                let type_name = before.split(':').nth(1).map(|s| s.trim().to_string());
                let default_value = Some(p[eq_pos + 1..].trim().to_string());
                Some(ApiParam {
                    name,
                    type_name,
                    default_value,
                    description: None,
                })
            } else {
                let parts: Vec<&str> = p.splitn(2, ':').collect();
                let name = parts[0].trim().to_string();
                let type_name = parts.get(1).map(|t| t.trim().to_string());
                Some(ApiParam {
                    name,
                    type_name,
                    default_value: None,
                    description: None,
                })
            }
        })
        .collect()
}

// =============================================================================
// Go 符号提取
// =============================================================================

/// 提取 Go 符号
fn extract_go_symbols(source: &str, include_private: bool) -> Vec<ApiSymbol> {
    let mut symbols = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    // 函数: func Name() / func (r *Receiver) Name()
    let fn_re = regex::Regex::new(
        r"^\s*func\s+(?:\((\w+)\s+\*?(\w+)\)\s+)?(\w+)\s*\(([^)]*)\)(?:\s*\(?([^){]*)\)?)?",
    )
    .unwrap();
    // 结构体: type Name struct {
    let struct_re = regex::Regex::new(r"^\s*type\s+(\w+)\s+struct\s*\{").unwrap();
    // 接口: type Name interface {
    let interface_re = regex::Regex::new(r"^\s*type\s+(\w+)\s+interface\s*\{").unwrap();
    // 类型别名: type Name = / type Name OtherType
    let type_re = regex::Regex::new(r"^\s*type\s+(\w+)\s+(=\s*)?(.+)").unwrap();
    // 常量: const Name = / const ( ... )
    let const_re = regex::Regex::new(r"^\s*const\s+(\w+)\s*=\s*(.+)").unwrap();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // 提取 Go 注释作为文档
        let docstring = if i > 0 {
            extract_go_comment(&lines, i)
        } else {
            None
        };

        // 函数
        if let Some(caps) = fn_re.captures(line) {
            let name = caps.get(3).unwrap().as_str().to_string();
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
            if !include_private && !is_exported {
                i += 1;
                continue;
            }

            let params_str = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(5).map(|m| m.as_str().trim().to_string());
            let receiver = caps.get(1).map(|_| {
                format!(
                    "({})",
                    caps.get(0)
                        .unwrap()
                        .as_str()
                        .split(')')
                        .next()
                        .unwrap_or("")
                )
            });

            let params = parse_go_params(params_str);
            let visibility = if is_exported {
                Some("exported".to_string())
            } else {
                None
            };
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Function,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params,
                return_type,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: receiver,
            });
            i += 1;
            continue;
        }

        // 结构体
        if let Some(caps) = struct_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
            if !include_private && !is_exported {
                i += 1;
                continue;
            }

            let fields = extract_go_struct_fields(&lines, i);
            let visibility = if is_exported {
                Some("exported".to_string())
            } else {
                None
            };
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Struct,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields,
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 接口
        if let Some(caps) = interface_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
            if !include_private && !is_exported {
                i += 1;
                continue;
            }

            let visibility = if is_exported {
                Some("exported".to_string())
            } else {
                None
            };
            let signature = line.trim().to_string();

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Interface,
                signature,
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 类型别名（跳过 struct 和 interface 声明，因为它们已被上面处理）
        if let Some(caps) = type_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            if name == "struct" || name == "interface" {
                i += 1;
                continue;
            }
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
            if !include_private && !is_exported {
                i += 1;
                continue;
            }

            let visibility = if is_exported {
                Some("exported".to_string())
            } else {
                None
            };

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::TypeAlias,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
            i += 1;
            continue;
        }

        // 常量
        if let Some(caps) = const_re.captures(line) {
            let name = caps.get(1).unwrap().as_str().to_string();
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
            if !include_private && !is_exported {
                i += 1;
                continue;
            }

            let visibility = if is_exported {
                Some("exported".to_string())
            } else {
                None
            };

            symbols.push(ApiSymbol {
                name,
                kind: SymbolKind::Constant,
                signature: line.trim().to_string(),
                docstring,
                visibility,
                line: i + 1,
                file_path: None,
                params: Vec::new(),
                return_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                is_async: false,
                parent: None,
            });
        }

        i += 1;
    }

    symbols
}

/// 提取 Go 注释作为文档
fn extract_go_comment(lines: &[&str], current_line: usize) -> Option<String> {
    let mut doc_lines = Vec::new();
    let mut i = current_line;
    while i > 0 {
        i -= 1;
        let prev = lines[i].trim();
        if prev.starts_with("//") {
            let content = prev.trim_start_matches("//").trim();
            doc_lines.push(content);
        } else if prev.is_empty() {
            // 空行可能分隔注释块
            if !doc_lines.is_empty() {
                break;
            }
        } else {
            break;
        }
    }
    if doc_lines.is_empty() {
        return None;
    }
    doc_lines.reverse();
    Some(doc_lines.join("\n"))
}

/// 提取 Go 结构体字段
fn extract_go_struct_fields(lines: &[&str], start_line: usize) -> Vec<ApiField> {
    let mut fields = Vec::new();
    let mut i = start_line + 1;
    let mut depth = 1;

    while i < lines.len() {
        let line = lines[i];
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return fields;
                    }
                }
                _ => {}
            }
        }

        if depth == 1 {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("//") {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 2 {
                    let name = parts[0].trim_end_matches(',').to_string();
                    let type_name = parts[1].trim_end_matches(',').to_string();
                    let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());
                    fields.push(ApiField {
                        name,
                        type_name: Some(type_name),
                        visibility: if is_exported {
                            Some("exported".to_string())
                        } else {
                            None
                        },
                        description: None,
                    });
                }
            }
        }
        i += 1;
    }
    fields
}

/// 解析 Go 参数
fn parse_go_params(params_str: &str) -> Vec<ApiParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            let parts: Vec<&str> = p.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let name = parts[0].trim().to_string();
                let type_name = Some(parts[1].trim().to_string());
                Some(ApiParam {
                    name,
                    type_name,
                    default_value: None,
                    description: None,
                })
            } else {
                let name = parts[0].trim().to_string();
                Some(ApiParam {
                    name,
                    type_name: None,
                    default_value: None,
                    description: None,
                })
            }
        })
        .collect()
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 构建干净的签名（从声明行到下一个 '{' 的内容）
fn build_clean_signature(lines: &[&str], start: usize, _open_brace: char) -> String {
    if start >= lines.len() {
        return String::new();
    }
    let mut sig = lines[start].trim().to_string();
    // 如果行尾没有 {，尝试连接下一行
    if !sig.contains('{') && start + 1 < lines.len() {
        let next = lines[start + 1].trim();
        if next == "{" || next.starts_with('{') {
            sig.push(' ');
            sig.push_str(next);
        }
    }
    sig
}

// =============================================================================
// Markdown 格式化
// =============================================================================

/// 将符号格式化为 Markdown 文档
pub fn format_doc(symbols: &[ApiSymbol], language: &DocLanguage, config: &ApiDocConfig) -> String {
    let mut output = String::new();

    // 标题
    output.push_str("# API 文档\n\n");
    output.push_str(&format!(
        "> 语言: {} | 符号总数: {}\n\n",
        language.as_str(),
        symbols.len()
    ));

    // 目录
    if config.generate_toc && !symbols.is_empty() {
        output.push_str("## 目录\n\n");

        // 按文件分组
        let groups = group_symbols_by_file(symbols);
        for (file, syms) in &groups {
            output.push_str(&format!(
                "- [{}](#{}) ({})\n",
                file,
                to_anchor(file),
                syms.len()
            ));
            for sym in syms {
                let anchor = format!("{}-{}", sym.name, sym.line);
                output.push_str(&format!(
                    "  - [`{}`](#{}) - *{}*\n",
                    sym.name,
                    anchor,
                    sym.kind.as_str()
                ));
            }
        }
        output.push('\n');
    }

    // 按文件分组输出
    let groups = group_symbols_by_file(symbols);
    for (file, syms) in &groups {
        let file_name = Path::new(file)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        output.push_str(&format!("## {}\n\n", file_name));
        output.push_str(&format!("> 文件: `{}`\n\n", file));

        for sym in syms {
            format_symbol_markdown(sym, &mut output, config);
        }
    }

    output
}

/// 按文件分组符号
fn group_symbols_by_file(symbols: &[ApiSymbol]) -> Vec<(String, Vec<&ApiSymbol>)> {
    let mut groups: std::collections::BTreeMap<String, Vec<&ApiSymbol>> =
        std::collections::BTreeMap::new();
    for sym in symbols {
        let file = sym
            .file_path
            .clone()
            .unwrap_or_else(|| "(unknown)".to_string());
        groups.entry(file).or_default().push(sym);
    }
    groups.into_iter().collect()
}

/// 格式化单个符号为 Markdown
fn format_symbol_markdown(sym: &ApiSymbol, output: &mut String, config: &ApiDocConfig) {
    let anchor = format!("{}-{}", sym.name, sym.line);
    output.push_str(&format!("### `{}` {{{}}}\n\n", sym.name, anchor));

    // 类型标签
    let kind_emoji = match sym.kind {
        SymbolKind::Function => "⚡",
        SymbolKind::Struct => "📦",
        SymbolKind::Enum => "🔢",
        SymbolKind::Trait => "🔌",
        SymbolKind::Module => "📁",
        SymbolKind::Class => "🏛️",
        SymbolKind::TypeAlias => "🏷️",
        SymbolKind::Constant => "🔒",
        SymbolKind::Interface => "🔗",
        SymbolKind::Impl => "⚙️",
    };
    output.push_str(&format!(
        "> **类型**: {} {} ",
        kind_emoji,
        sym.kind.as_str()
    ));

    if let Some(ref vis) = sym.visibility {
        output.push_str(&format!("| **可见性**: `{}` ", vis));
    }
    if sym.is_async {
        output.push_str("| **异步**: ✓ ");
    }
    output.push_str(&format!("| **行号**: {}\n\n", sym.line));

    // 签名
    output.push_str("**签名**:\n\n```\n");
    output.push_str(&sym.signature);
    output.push_str("\n```\n\n");

    // 文档注释
    if let Some(ref doc) = sym.docstring {
        if !doc.is_empty() {
            output.push_str("**描述**:\n\n");
            output.push_str(doc);
            output.push_str("\n\n");
        }
    }

    // 参数
    if !sym.params.is_empty() {
        output.push_str("**参数**:\n\n");
        output.push_str("| 名称 | 类型 | 默认值 |\n");
        output.push_str("|------|------|--------|\n");
        for param in &sym.params {
            let type_name = param.type_name.as_deref().unwrap_or("-");
            let default = param.default_value.as_deref().unwrap_or("-");
            output.push_str(&format!(
                "| `{}` | `{}` | `{}` |\n",
                param.name, type_name, default
            ));
        }
        output.push('\n');
    }

    // 返回类型
    if let Some(ref ret) = sym.return_type {
        if config.include_types {
            output.push_str(&format!("**返回类型**: `{}`\n\n", ret));
        }
    }

    // 字段
    if !sym.fields.is_empty() {
        output.push_str("**字段**:\n\n");
        output.push_str("| 名称 | 类型 | 可见性 |\n");
        output.push_str("|------|------|--------|\n");
        for field in &sym.fields {
            let type_name = field.type_name.as_deref().unwrap_or("-");
            let vis = field.visibility.as_deref().unwrap_or("-");
            output.push_str(&format!(
                "| `{}` | `{}` | `{}` |\n",
                field.name, type_name, vis
            ));
        }
        output.push('\n');
    }

    // 枚举变体
    if !sym.variants.is_empty() {
        output.push_str("**变体**:\n\n");
        for variant in &sym.variants {
            output.push_str(&format!("- `{}`\n", variant));
        }
        output.push('\n');
    }

    // 父级
    if let Some(ref parent) = sym.parent {
        output.push_str(&format!("**所属**: `{}`\n\n", parent));
    }

    output.push_str("---\n\n");
}

/// 转换为 anchor 友好的字符串
fn to_anchor(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .to_lowercase()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 语言检测测试 ──

    #[test]
    fn test_detect_language_rust() {
        assert_eq!(
            detect_language_from_path(Path::new("src/main.rs")),
            Some(DocLanguage::Rust)
        );
    }

    #[test]
    fn test_detect_language_python() {
        assert_eq!(
            detect_language_from_path(Path::new("app/main.py")),
            Some(DocLanguage::Python)
        );
    }

    #[test]
    fn test_detect_language_typescript() {
        assert_eq!(
            detect_language_from_path(Path::new("src/App.tsx")),
            Some(DocLanguage::TypeScript)
        );
    }

    #[test]
    fn test_detect_language_go() {
        assert_eq!(
            detect_language_from_path(Path::new("main.go")),
            Some(DocLanguage::Go)
        );
    }

    #[test]
    fn test_detect_language_unknown() {
        assert_eq!(detect_language_from_path(Path::new("README.md")), None);
    }

    // ── Rust 符号提取测试 ──

    #[test]
    fn test_extract_rust_pub_fn() {
        let source = r#"
/// Adds two numbers
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "add");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].params.len(), 2);
        assert_eq!(symbols[0].return_type, Some("i32".to_string()));
        assert!(symbols[0].docstring.is_some());
        assert!(!symbols[0].is_async);
    }

    #[test]
    fn test_extract_rust_async_fn() {
        let source = r#"
/// Fetches data
pub async fn fetch_data(url: &str) -> Result<String, Error> {
    Ok(String::new())
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "fetch_data");
        assert!(symbols[0].is_async);
    }

    #[test]
    fn test_extract_rust_private_fn_excluded() {
        let source = r#"
fn helper() -> bool {
    true
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert!(symbols.is_empty());
    }

    #[test]
    fn test_extract_rust_private_fn_included() {
        let source = r#"
fn helper() -> bool {
    true
}
"#;
        let symbols = extract_rust_symbols(source, true);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "helper");
    }

    #[test]
    fn test_extract_rust_pub_struct() {
        let source = r#"
/// A point in 2D space
pub struct Point {
    pub x: f64,
    pub y: f64,
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Point");
        assert_eq!(symbols[0].kind, SymbolKind::Struct);
        assert_eq!(symbols[0].fields.len(), 2);
        assert_eq!(symbols[0].fields[0].name, "x");
        assert_eq!(symbols[0].fields[0].type_name, Some("f64".to_string()));
    }

    #[test]
    fn test_extract_rust_pub_enum() {
        let source = r#"
/// Status of the operation
pub enum Status {
    Success,
    Failure(String),
    Pending { progress: u8 },
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Status");
        assert_eq!(symbols[0].kind, SymbolKind::Enum);
        assert!(symbols[0].variants.contains(&"Success".to_string()));
        assert!(symbols[0].variants.contains(&"Failure".to_string()));
        assert!(symbols[0].variants.contains(&"Pending".to_string()));
    }

    #[test]
    fn test_extract_rust_pub_trait() {
        let source = r#"
/// A drawable object
pub trait Drawable {
    fn draw(&self);
    fn area(&self) -> f64;
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Drawable");
        assert_eq!(symbols[0].kind, SymbolKind::Trait);
    }

    #[test]
    fn test_extract_rust_pub_mod() {
        let source = "pub mod utils;";
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "utils");
        assert_eq!(symbols[0].kind, SymbolKind::Module);
    }

    #[test]
    fn test_extract_rust_type_alias() {
        let source = "pub type UserId = u64;";
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "UserId");
        assert_eq!(symbols[0].kind, SymbolKind::TypeAlias);
    }

    #[test]
    fn test_extract_rust_const() {
        let source = "pub const MAX_SIZE: usize = 1024;";
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "MAX_SIZE");
        assert_eq!(symbols[0].kind, SymbolKind::Constant);
    }

    #[test]
    fn test_extract_rust_impl_block() {
        let source = r#"
impl MyStruct {
    pub fn new() -> Self {
        Self {}
    }
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert!(symbols.iter().any(|s| s.kind == SymbolKind::Impl));
    }

    // ── Python 符号提取测试 ──

    #[test]
    fn test_extract_python_function() {
        let source = r#"
def greet(name: str) -> str:
    """Greet a person by name."""
    return f"Hello, {name}"
"#;
        let symbols = extract_python_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "greet");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].params.len(), 1);
        assert_eq!(symbols[0].params[0].name, "name");
        assert_eq!(symbols[0].params[0].type_name, Some("str".to_string()));
        assert_eq!(symbols[0].return_type, Some("str".to_string()));
        assert!(symbols[0].docstring.is_some());
        assert!(symbols[0]
            .docstring
            .as_deref()
            .unwrap()
            .contains("Greet a person"));
    }

    #[test]
    fn test_extract_python_async_function() {
        let source = r#"
async def fetch(url: str) -> dict:
    return {}
"#;
        let symbols = extract_python_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "fetch");
        assert!(symbols[0].is_async);
    }

    #[test]
    fn test_extract_python_class() {
        let source = r#"
class User:
    """Represents a user."""
    def __init__(self, name: str):
        self.name = name
"#;
        let symbols = extract_python_symbols(source, false);
        assert!(symbols
            .iter()
            .any(|s| s.kind == SymbolKind::Class && s.name == "User"));
    }

    #[test]
    fn test_extract_python_private_excluded() {
        let source = "def _helper(): pass";
        let symbols = extract_python_symbols(source, false);
        assert!(symbols.is_empty());
    }

    #[test]
    fn test_extract_python_private_included() {
        let source = "def _helper(): pass";
        let symbols = extract_python_symbols(source, true);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "_helper");
    }

    // ── JavaScript/TypeScript 符号提取测试 ──

    #[test]
    fn test_extract_js_function() {
        let source = r#"
/**
 * Adds two numbers
 * @param {number} a
 * @param {number} b
 * @returns {number}
 */
export function add(a, b) {
    return a + b;
}
"#;
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "add");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].visibility, Some("export".to_string()));
        assert!(symbols[0].docstring.is_some());
    }

    #[test]
    fn test_extract_ts_arrow_function() {
        let source = "export const multiply = (a: number, b: number): number => a * b;";
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "multiply");
        assert_eq!(symbols[0].return_type, Some("number".to_string()));
    }

    #[test]
    fn test_extract_ts_class() {
        let source = r#"
export class Calculator {
    private value: number = 0;

    public add(x: number): number {
        this.value += x;
        return this.value;
    }
}
"#;
        let symbols = extract_js_ts_symbols(source, false);
        let class_sym = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Class)
            .unwrap();
        assert_eq!(class_sym.name, "Calculator");
        assert_eq!(class_sym.fields.len(), 1);
        assert_eq!(class_sym.fields[0].name, "value");
        assert_eq!(class_sym.fields[0].visibility, Some("private".to_string()));
    }

    #[test]
    fn test_extract_ts_interface() {
        let source = r#"
export interface Config {
    url: string;
    port: number;
}
"#;
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Config");
        assert_eq!(symbols[0].kind, SymbolKind::Interface);
    }

    #[test]
    fn test_extract_ts_enum() {
        let source = r#"
export enum Color {
    Red,
    Green,
    Blue,
}
"#;
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Color");
        assert_eq!(symbols[0].kind, SymbolKind::Enum);
        assert_eq!(symbols[0].variants.len(), 3);
    }

    #[test]
    fn test_extract_ts_type_alias() {
        let source = "export type ID = string | number;";
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "ID");
        assert_eq!(symbols[0].kind, SymbolKind::TypeAlias);
    }

    // ── Go 符号提取测试 ──

    #[test]
    fn test_extract_go_exported_function() {
        let source = r#"
// Add returns the sum of two integers.
func Add(a int, b int) int {
    return a + b
}
"#;
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Add");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].params.len(), 2);
        assert_eq!(symbols[0].return_type, Some("int".to_string()));
        assert!(symbols[0].docstring.is_some());
        assert!(symbols[0]
            .docstring
            .as_deref()
            .unwrap()
            .contains("returns the sum"));
    }

    #[test]
    fn test_extract_go_unexported_excluded() {
        let source = "func helper() bool { return true }";
        let symbols = extract_go_symbols(source, false);
        assert!(symbols.is_empty());
    }

    #[test]
    fn test_extract_go_unexported_included() {
        let source = "func helper() bool { return true }";
        let symbols = extract_go_symbols(source, true);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "helper");
    }

    #[test]
    fn test_extract_go_struct() {
        let source = r#"
// User represents a user in the system.
type User struct {
    Name string
    Age  int
}
"#;
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "User");
        assert_eq!(symbols[0].kind, SymbolKind::Struct);
        assert_eq!(symbols[0].fields.len(), 2);
        assert_eq!(symbols[0].fields[0].name, "Name");
        assert_eq!(symbols[0].fields[0].type_name, Some("string".to_string()));
    }

    #[test]
    fn test_extract_go_interface() {
        let source = r#"
type Reader interface {
    Read(p []byte) (n int, err error)
}
"#;
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Reader");
        assert_eq!(symbols[0].kind, SymbolKind::Interface);
    }

    #[test]
    fn test_extract_go_method() {
        let source = r#"
func (s *Server) Start(port int) error {
    return nil
}
"#;
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Start");
        assert!(symbols[0].parent.is_some());
    }

    // ── Markdown 格式化测试 ──

    #[test]
    fn test_format_doc_basic() {
        let symbols = vec![ApiSymbol {
            name: "add".to_string(),
            kind: SymbolKind::Function,
            signature: "pub fn add(a: i32, b: i32) -> i32".to_string(),
            docstring: Some("Adds two numbers".to_string()),
            visibility: Some("pub".to_string()),
            line: 1,
            file_path: Some("src/math.rs".to_string()),
            params: vec![
                ApiParam {
                    name: "a".to_string(),
                    type_name: Some("i32".to_string()),
                    default_value: None,
                    description: None,
                },
                ApiParam {
                    name: "b".to_string(),
                    type_name: Some("i32".to_string()),
                    default_value: None,
                    description: None,
                },
            ],
            return_type: Some("i32".to_string()),
            fields: Vec::new(),
            variants: Vec::new(),
            is_async: false,
            parent: None,
        }];
        let config = ApiDocConfig::default();
        let markdown = format_doc(&symbols, &DocLanguage::Rust, &config);

        assert!(markdown.contains("# API 文档"));
        assert!(markdown.contains("`add`"));
        assert!(markdown.contains("Adds two numbers"));
        assert!(markdown.contains("pub fn add"));
        assert!(markdown.contains("`a`"));
        assert!(markdown.contains("`b`"));
        assert!(markdown.contains("`i32`"));
    }

    #[test]
    fn test_format_doc_with_toc() {
        let symbols = vec![ApiSymbol {
            name: "add".to_string(),
            kind: SymbolKind::Function,
            signature: "fn add()".to_string(),
            docstring: None,
            visibility: None,
            line: 1,
            file_path: Some("src/lib.rs".to_string()),
            params: Vec::new(),
            return_type: None,
            fields: Vec::new(),
            variants: Vec::new(),
            is_async: false,
            parent: None,
        }];
        let config = ApiDocConfig::default();
        let markdown = format_doc(&symbols, &DocLanguage::Rust, &config);
        assert!(markdown.contains("## 目录"));
        assert!(markdown.contains("`add`"));
    }

    #[test]
    fn test_format_doc_without_toc() {
        let symbols = vec![ApiSymbol {
            name: "add".to_string(),
            kind: SymbolKind::Function,
            signature: "fn add()".to_string(),
            docstring: None,
            visibility: None,
            line: 1,
            file_path: Some("src/lib.rs".to_string()),
            params: Vec::new(),
            return_type: None,
            fields: Vec::new(),
            variants: Vec::new(),
            is_async: false,
            parent: None,
        }];
        let config = ApiDocConfig {
            generate_toc: false,
            ..Default::default()
        };
        let markdown = format_doc(&symbols, &DocLanguage::Rust, &config);
        assert!(!markdown.contains("## 目录"));
    }

    #[test]
    fn test_format_doc_struct_fields() {
        let symbols = vec![ApiSymbol {
            name: "Point".to_string(),
            kind: SymbolKind::Struct,
            signature: "pub struct Point".to_string(),
            docstring: None,
            visibility: Some("pub".to_string()),
            line: 1,
            file_path: Some("src/geo.rs".to_string()),
            params: Vec::new(),
            return_type: None,
            fields: vec![
                ApiField {
                    name: "x".to_string(),
                    type_name: Some("f64".to_string()),
                    visibility: Some("pub".to_string()),
                    description: None,
                },
                ApiField {
                    name: "y".to_string(),
                    type_name: Some("f64".to_string()),
                    visibility: Some("pub".to_string()),
                    description: None,
                },
            ],
            variants: Vec::new(),
            is_async: false,
            parent: None,
        }];
        let config = ApiDocConfig::default();
        let markdown = format_doc(&symbols, &DocLanguage::Rust, &config);
        assert!(markdown.contains("**字段**"));
        assert!(markdown.contains("`x`"));
        assert!(markdown.contains("`y`"));
    }

    #[test]
    fn test_format_doc_enum_variants() {
        let symbols = vec![ApiSymbol {
            name: "Color".to_string(),
            kind: SymbolKind::Enum,
            signature: "pub enum Color".to_string(),
            docstring: None,
            visibility: Some("pub".to_string()),
            line: 1,
            file_path: Some("src/color.rs".to_string()),
            params: Vec::new(),
            return_type: None,
            fields: Vec::new(),
            variants: vec!["Red".to_string(), "Green".to_string(), "Blue".to_string()],
            is_async: false,
            parent: None,
        }];
        let config = ApiDocConfig::default();
        let markdown = format_doc(&symbols, &DocLanguage::Rust, &config);
        assert!(markdown.contains("**变体**"));
        assert!(markdown.contains("`Red`"));
        assert!(markdown.contains("`Green`"));
        assert!(markdown.contains("`Blue`"));
    }

    // ── ApiDocGenerator 集成测试 ──

    #[test]
    fn test_generator_single_file() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(
            &file_path,
            r#"
/// A calculator
pub struct Calculator {
    pub value: i32,
}

impl Calculator {
    /// Creates a new calculator
    pub fn new() -> Self {
        Self { value: 0 }
    }

    /// Adds a number
    pub fn add(&mut self, x: i32) -> i32 {
        self.value += x;
        self.value
    }
}
"#,
        )
        .unwrap();

        let config = ApiDocConfig::default();
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(&file_path, Some("rust")).unwrap();

        assert_eq!(result.file_count, 1);
        assert!(result.symbol_count >= 2); // Calculator + impl block
        assert!(result.markdown.contains("Calculator"));
        assert!(result.markdown.contains("add"));
    }

    #[test]
    fn test_generator_directory() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            r#"
pub fn greet(name: &str) -> String {
    format!("Hello, {}", name)
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("utils.rs"),
            r#"
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
"#,
        )
        .unwrap();

        let config = ApiDocConfig {
            recursive: false,
            ..Default::default()
        };
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(dir.path(), Some("rust")).unwrap();

        assert_eq!(result.file_count, 2);
        assert!(result.symbol_count >= 2);
        assert!(result.markdown.contains("greet"));
        assert!(result.markdown.contains("add"));
    }

    #[test]
    fn test_generator_include_private() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("private.rs");
        std::fs::write(
            &file_path,
            r#"
fn internal_helper() -> bool {
    true
}

pub fn public_api() -> bool {
    internal_helper()
}
"#,
        )
        .unwrap();

        let config = ApiDocConfig {
            include_private: true,
            ..Default::default()
        };
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(&file_path, Some("rust")).unwrap();

        assert!(result.symbol_count >= 2);
        assert!(result.markdown.contains("internal_helper"));
        assert!(result.markdown.contains("public_api"));
    }

    #[test]
    fn test_generator_exclude_private() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("private.rs");
        std::fs::write(
            &file_path,
            r#"
fn internal_helper() -> bool {
    true
}

pub fn public_api() -> bool {
    internal_helper()
}
"#,
        )
        .unwrap();

        let config = ApiDocConfig::default();
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(&file_path, Some("rust")).unwrap();

        assert!(result.symbol_count >= 1);
        assert!(result.markdown.contains("public_api"));
        assert!(!result.markdown.contains("internal_helper"));
    }

    #[test]
    fn test_generator_no_docstrings() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("nodoc.rs");
        std::fs::write(
            &file_path,
            r#"
/// This is a documented function
pub fn documented() -> i32 {
    42
}
"#,
        )
        .unwrap();

        let config = ApiDocConfig {
            include_docstrings: false,
            ..Default::default()
        };
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(&file_path, Some("rust")).unwrap();

        assert_eq!(result.symbol_count, 1);
        assert!(result.markdown.contains("documented"));
        assert!(!result.markdown.contains("This is a documented function"));
    }

    #[test]
    fn test_generator_auto_detect_language() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.py");
        std::fs::write(
            &file_path,
            r#"
def hello(name: str) -> str:
    """Say hello"""
    return f"Hello, {name}"
"#,
        )
        .unwrap();

        let config = ApiDocConfig::default();
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(&file_path, None).unwrap();

        assert_eq!(result.language, "python");
        assert!(result.symbol_count >= 1);
        assert!(result.markdown.contains("hello"));
    }

    #[test]
    fn test_generator_invalid_path() {
        let config = ApiDocConfig::default();
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(Path::new("nonexistent_path_12345"), Some("rust"));
        assert!(result.is_err());
    }

    #[test]
    fn test_generator_unsupported_language() {
        let config = ApiDocConfig::default();
        let generator = ApiDocGenerator::new(config);
        let result = generator.generate_docs(Path::new("src/main.rs"), Some("haskell"));
        assert!(result.is_err());
    }

    // ── DocLanguage 测试 ──

    #[test]
    fn test_doc_language_from_str() {
        assert_eq!(DocLanguage::from_str("rust"), Some(DocLanguage::Rust));
        assert_eq!(DocLanguage::from_str("RUST"), Some(DocLanguage::Rust));
        assert_eq!(DocLanguage::from_str("js"), Some(DocLanguage::JavaScript));
        assert_eq!(DocLanguage::from_str("ts"), Some(DocLanguage::TypeScript));
        assert_eq!(DocLanguage::from_str("golang"), Some(DocLanguage::Go));
        assert_eq!(DocLanguage::from_str("unknown"), None);
    }

    #[test]
    fn test_doc_language_extensions() {
        assert_eq!(DocLanguage::Rust.extensions(), &["rs"]);
        assert_eq!(DocLanguage::Python.extensions(), &["py"]);
        assert!(DocLanguage::JavaScript.extensions().contains(&"js"));
        assert!(DocLanguage::TypeScript.extensions().contains(&"tsx"));
        assert_eq!(DocLanguage::Go.extensions(), &["go"]);
    }

    // ── ApiDocConfig 测试 ──

    #[test]
    fn test_api_doc_config_default() {
        let config = ApiDocConfig::default();
        assert_eq!(config.language, "auto");
        assert_eq!(config.output_format, "markdown");
        assert!(!config.include_private);
        assert!(config.recursive);
        assert!(config.include_docstrings);
        assert!(config.generate_toc);
    }

    // ── 多语言符号提取综合测试 ──

    #[test]
    fn test_extract_symbols_dispatch() {
        let rust_source = "pub fn hello() {}";
        let py_source = "def hello(): pass";
        let js_source = "export function hello() {}";
        let go_source = "func Hello() {}";

        let rust_syms = extract_symbols(rust_source, &DocLanguage::Rust, false);
        let py_syms = extract_symbols(py_source, &DocLanguage::Python, false);
        let js_syms = extract_symbols(js_source, &DocLanguage::JavaScript, false);
        let go_syms = extract_symbols(go_source, &DocLanguage::Go, false);

        assert_eq!(rust_syms.len(), 1);
        assert_eq!(py_syms.len(), 1);
        assert_eq!(js_syms.len(), 1);
        assert_eq!(go_syms.len(), 1);
    }

    #[test]
    fn test_js_private_excluded() {
        let source = "function _internal() { return true; }";
        let symbols = extract_js_ts_symbols(source, false);
        assert!(symbols.is_empty());
    }

    #[test]
    fn test_js_async_function() {
        let source = "export async function loadData() { return await fetch('/api'); }";
        let symbols = extract_js_ts_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert!(symbols[0].is_async);
    }

    #[test]
    fn test_go_const() {
        let source = "const MaxRetries = 3";
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "MaxRetries");
        assert_eq!(symbols[0].kind, SymbolKind::Constant);
    }

    #[test]
    fn test_go_type_alias() {
        let source = "type UserID = int64";
        let symbols = extract_go_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "UserID");
        assert_eq!(symbols[0].kind, SymbolKind::TypeAlias);
    }

    #[test]
    fn test_rust_docstring_attribute_skip() {
        let source = r#"
#[derive(Debug)]
/// A test struct
pub struct Test {
    pub field: i32,
}
"#;
        let symbols = extract_rust_symbols(source, false);
        assert_eq!(symbols.len(), 1);
        assert!(symbols[0].docstring.is_some());
        assert!(symbols[0]
            .docstring
            .as_deref()
            .unwrap()
            .contains("A test struct"));
    }
}
