//! Bash / Shell 语言提取器
//!
//! 配置 tree-sitter-bash 语法树的节点类型映射：
//! - `function_definition` 函数声明（`name() { ... }` 或 `function name { ... }`）
//! - `variable_assignment` 变量赋值（`foo=bar`，可为 `export`/`local` 等声明命令包裹）
//! - `command` 命令调用
//! - 无类/接口/结构体/枚举类型别名等概念

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor, VariableInfo};
use super::helpers::{get_child_by_field, get_node_text};

/// Bash 语言提取器
pub struct BashExtractor;

impl BashExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for BashExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for BashExtractor {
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
        &[]
    }

    fn enum_types(&self) -> &[&str] {
        &[]
    }

    fn type_alias_types(&self) -> &[&str] {
        &[]
    }

    fn import_types(&self) -> &[&str] {
        &[]
    }

    fn call_types(&self) -> &[&str] {
        &["command"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_assignment"]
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

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let sig = get_node_text(node, source).to_string();
        Some(sig)
    }

    fn get_visibility(&self, _node: SyntaxNode, _source: &str) -> Option<Visibility> {
        // Bash 无私有/公开区分，均视为公开
        Some(Visibility::Public)
    }

    fn is_exported(&self, _node: SyntaxNode, _source: &str) -> bool {
        true
    }

    fn is_static(&self, _node: SyntaxNode, _source: &str) -> bool {
        false
    }

    fn is_const(&self, _node: SyntaxNode) -> bool {
        // Bash 变量赋值均视为变量；readonly 属于命令而非声明，忽略
        false
    }

    fn get_receiver_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> {
        None
    }

    fn get_return_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> {
        None
    }

    fn resolve_name(&self, node: SyntaxNode, source: &str) -> Option<String> {
        match node.kind() {
            "function_definition" | "variable_assignment" => {
                let name = get_child_by_field(node, "name")?;
                let text = get_node_text(name, source).trim().to_string();
                if text.is_empty() {
                    None
                } else {
                    Some(text)
                }
            }
            _ => None,
        }
    }

    fn extract_variables(&self, node: SyntaxNode, source: &str) -> Vec<VariableInfo> {
        if node.kind() != "variable_assignment" {
            return Vec::new();
        }
        let name_node = match get_child_by_field(node, "name") {
            Some(n) => n,
            None => return Vec::new(),
        };
        let name = get_node_text(name_node, source).trim().to_string();
        if name.is_empty() {
            return Vec::new();
        }
        let kind = if self.is_const(node) {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        vec![VariableInfo {
            name,
            kind,
            signature: None,
            delegate_to_function: false,
        }]
    }

    fn extract_import(&self, _node: SyntaxNode, _source: &str) -> Option<ImportInfo> {
        None
    }
}