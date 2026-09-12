//! R 语言提取器
//!
//! 基于 tree-sitter-r（r-lib）语法解析。R 函数以
//! `name <- function(args) { body }` 形式定义，tree-sitter-r 将其解析为
//! `binary_operator`（左: identifier，右: function_definition）。因此函数名
//! 通过父节点 `binary_operator` 的左侧 `identifier` 解析。

use tree_sitter::Node as SyntaxNode;

use super::trait_def::LanguageExtractor;
use super::helpers::get_node_text;

/// R 语言提取器
pub struct RExtractor;

impl RExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for RExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_definition"]
    }

    fn class_types(&self) -> &[&str] {
        &[]
    }

    fn method_types(&self) -> &[&str] {
        &[]
    }

    fn interface_types(&self) -> &[&str] {
        &[]
    }

    fn struct_types(&self) -> &[&str] {
        &["function_definition"]
    }

    fn enum_types(&self) -> &[&str] {
        &[]
    }

    fn type_alias_types(&self) -> &[&str] {
        &[]
    }

    fn import_types(&self) -> &[&str] {
        &["call"] // library(...)/require(...) 引入包；由 extractCall 以未解析引用记录
    }

    fn call_types(&self) -> &[&str] {
        &["call"]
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
        None
    }

    fn methods_are_top_level(&self) -> bool {
        true
    }

    /// R 函数名不在 function_definition 上，而在父节点 binary_operator 的左侧
    /// identifier 里（`add_two <- function(...)`）。
    fn resolve_name(&self, node: SyntaxNode, source: &str) -> Option<String> {
        if node.kind() != "function_definition" {
            return None;
        }
        let parent = node.parent()?;
        if parent.kind() != "binary_operator" {
            return None;
        }
        let first = parent.child(0)?;
        if first.kind() == "identifier" {
            return Some(get_node_text(first, source).to_string());
        }
        None
    }
}