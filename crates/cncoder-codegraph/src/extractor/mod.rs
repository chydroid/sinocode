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

pub use trait_def::{LanguageExtractor, ImportInfo, VariableInfo};
pub use engine::{TreeSitterExtractor, ExtractionEngine};
pub use rust_extractor::RustExtractor;
pub use typescript_extractor::TypeScriptExtractor;
pub use python_extractor::PythonExtractor;
pub use go_extractor::GoExtractor;
pub use java_extractor::JavaExtractor;
pub use c_extractor::CExtractor;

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
        "java" | "kt" | "kts" => Language::Java,
        "c" | "h" => Language::C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => Language::Cpp,
        _ => Language::Unknown,
    }
}
