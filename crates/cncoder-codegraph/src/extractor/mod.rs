//! 代码提取管线
//!
//! 对应 codegraph 的 src/extraction/ 目录
//!
//! 使用 tree-sitter 解析源代码 AST，通过 [`LanguageExtractor`] trait
//! 支持多语言提取，生成节点（Node）与边（Edge）。
//!
//! ## 模块结构
//!
//! - [`trait`]：LanguageExtractor trait 定义与 ImportInfo
//! - [`helpers`]：tree-sitter 节点辅助函数
//! - [`engine`]：TreeSitterExtractor 核心提取引擎
//! - [`rust_extractor`]：Rust 语言提取器
//! - [`typescript_extractor`]：TypeScript/JavaScript 提取器
//! - [`python_extractor`]：Python 提取器
//! - [`go_extractor`]：Go 提取器

pub mod trait_def;
pub mod helpers;
pub mod engine;
pub mod rust_extractor;
pub mod typescript_extractor;
pub mod python_extractor;
pub mod go_extractor;
pub mod java_extractor;
pub mod c_extractor;
pub mod php_extractor;
pub mod html_extractor;
pub mod csharp_extractor;
pub mod ruby_extractor;
pub mod swift_extractor;
pub mod kotlin_extractor;
pub mod dart_extractor;
pub mod lua_extractor;

pub use trait_def::{LanguageExtractor, ImportInfo, VariableInfo};
pub use engine::{TreeSitterExtractor, ExtractionEngine};
pub use rust_extractor::RustExtractor;
pub use typescript_extractor::TypeScriptExtractor;
pub use python_extractor::PythonExtractor;
pub use go_extractor::GoExtractor;
pub use java_extractor::JavaExtractor;
pub use c_extractor::CExtractor;
pub use php_extractor::PhpExtractor;
pub use html_extractor::HtmlExtractor;
pub use csharp_extractor::CSharpExtractor;
pub use ruby_extractor::RubyExtractor;
pub use swift_extractor::SwiftExtractor;
pub use kotlin_extractor::KotlinExtractor;
pub use dart_extractor::DartExtractor;
pub use lua_extractor::LuaExtractor;

use crate::types::Language;

/// 根据语言获取对应的提取器
pub fn get_extractor(language: Language) -> Option<Box<dyn LanguageExtractor>> {
    match language {
        Language::Rust => Some(Box::new(RustExtractor::new())),
        Language::TypeScript | Language::Tsx => {
            Some(Box::new(TypeScriptExtractor::new()))
        }
        Language::JavaScript | Language::Jsx => {
            Some(Box::new(TypeScriptExtractor::new_javascript()))
        }
        Language::Python => Some(Box::new(PythonExtractor::new())),
        Language::Go => Some(Box::new(GoExtractor::new())),
        Language::Java => Some(Box::new(JavaExtractor::new())),
        Language::C => Some(Box::new(CExtractor::new_c())),
        Language::Cpp => Some(Box::new(CExtractor::new())),
        Language::Php => Some(Box::new(PhpExtractor::new())),
        Language::Html => Some(Box::new(HtmlExtractor::new())),
        Language::CSharp => Some(Box::new(CSharpExtractor::new())),
        Language::Ruby => Some(Box::new(RubyExtractor::new())),
        Language::Swift => Some(Box::new(SwiftExtractor::new())),
        Language::Kotlin => Some(Box::new(KotlinExtractor::new())),
        Language::Dart => Some(Box::new(DartExtractor::new())),
        Language::Lua => Some(Box::new(LuaExtractor::new())),
        _ => None,
    }
}

/// 根据文件扩展名推断语言
pub fn detect_language(file_path: &str) -> Language {
    let ext = file_path.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "rs" => Language::Rust,
        "ts" => Language::TypeScript,
        "tsx" => Language::Tsx,
        "js" | "mjs" | "cjs" => Language::JavaScript,
        "jsx" => Language::Jsx,
        "py" | "pyi" | "pyx" => Language::Python,
        "go" => Language::Go,
        "java" => Language::Java,
        "c" | "h" => Language::C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => Language::Cpp,
        // PHP
        "php" | "module" | "install" | "theme" | "inc" => Language::Php,
        // HTML
        "html" | "htm" => Language::Html,
        // CSharp
        "cs" => Language::CSharp,
        // Ruby
        "rb" | "rake" => Language::Ruby,
        // Swift
        "swift" => Language::Swift,
        // Kotlin
        "kt" | "kts" => Language::Kotlin,
        // Dart
        "dart" => Language::Dart,
        // Lua
        "lua" => Language::Lua,
        _ => Language::Unknown,
    }
}
