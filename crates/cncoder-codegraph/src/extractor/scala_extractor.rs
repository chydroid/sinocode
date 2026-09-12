//! Scala 语言提取器
//!
//! 基于 tree-sitter-scala 语法解析：
//! - `class_definition` / `object_definition` / `enum_definition` → 类
//! - `trait_definition` → 接口/trait
//! - `function_definition` / `function_declaration` → 方法/函数（类内为方法）
//! - `type_definition` → 类型别名
//! - `import` 引入包

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Scala 语言提取器
pub struct ScalaExtractor;

impl ScalaExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ScalaExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for ScalaExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_definition", "function_declaration"]
    }

    fn class_types(&self) -> &[&str] {
        &["class_definition", "object_definition", "enum_definition"]
    }

    fn method_types(&self) -> &[&str] {
        &["function_definition", "function_declaration"]
    }

    fn interface_types(&self) -> &[&str] {
        &["trait_definition"]
    }

    fn struct_types(&self) -> &[&str] {
        &[]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_definition"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["type_definition"]
    }

    fn import_types(&self) -> &[&str] {
        // tree-sitter-scala 引入语句节点可选形态
        &["import_statement", "import_declaration", "import"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &[]
    }

    fn field_types(&self) -> &[&str] {
        &[]
    }

    fn property_types(&self) -> &[&str] {
        &[]
    }

    fn name_field(&self) -> &str {
        "name"
    }

    fn body_field(&self) -> &str {
        "body"
    }

    fn params_field(&self) -> &str {
        "parameters"
    }

    fn return_field(&self) -> Option<&str> {
        Some("return_type")
    }

    fn methods_are_top_level(&self) -> bool {
        false
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let text = get_node_text(node, source).trim().to_string();
        let text = text.split('\n').next().unwrap_or(&text).trim().to_string();
        Some(text)
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        get_child_by_field(node, "return_type").map(|n| get_node_text(n, source).trim().to_string())
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        let text = get_node_text(node, source);
        if text.contains("private") {
            Some(Visibility::Private)
        } else if text.contains("protected") {
            Some(Visibility::Protected)
        } else {
            Some(Visibility::Public)
        }
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let text = get_node_text(node, source).trim().to_string();
        if let Some(rest) = text.strip_prefix("import ") {
            let module_name = rest.trim().trim_end_matches(';').trim().to_string();
            if !module_name.is_empty() {
                return Some(ImportInfo {
                    module_name,
                    signature: text,
                    handled_refs: false,
                });
            }
        }
        None
    }
}