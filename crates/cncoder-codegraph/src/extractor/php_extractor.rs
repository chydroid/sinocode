//! PHP 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/php.ts
//!
//! 配置 tree-sitter-php 语法树的节点类型映射和 PHP 特有的提取逻辑：
//! - 类/方法/接口/trait/枚举声明
//! - 命名空间 use 导入（namespace_use_declaration）
//! - include/require 表达式
//! - 可见性修饰符（public/protected/private）
//! - 导出符号检测（public/protected 修饰符）

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// PHP 语言提取器
pub struct PhpExtractor;

impl PhpExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PhpExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for PhpExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_declaration", "method_declaration"]
    }

    fn class_types(&self) -> &[&str] {
        &["class_declaration"]
    }

    fn method_types(&self) -> &[&str] {
        &["method_declaration"]
    }

    fn interface_types(&self) -> &[&str] {
        &["interface_declaration"]
    }

    fn struct_types(&self) -> &[&str] {
        &["class_declaration"]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_declaration"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["trait_declaration", "type_declaration"]
    }

    fn import_types(&self) -> &[&str] {
        &["namespace_use_declaration", "include_expression", "require_expression"]
    }

    fn call_types(&self) -> &[&str] {
        &["function_call_expression", "method_call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["assignment_expression", "augmented_assignment_expression"]
    }

    fn field_types(&self) -> &[&str] {
        &["property_declaration"]
    }

    fn property_types(&self) -> &[&str] {
        &["property_declaration"]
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
        let params = get_child_by_field(node, "parameters")?;
        let mut sig = get_node_text(params, source).to_string();
        if let Some(return_type) = get_child_by_field(node, "return_type") {
            sig.push_str(": ");
            sig.push_str(get_node_text(return_type, source));
        }
        Some(sig)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        // PHP: public/protected 修饰符表示导出
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    let text = get_node_text(child, source);
                    if text == "public" || text == "protected" {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    let text = get_node_text(child, source);
                    return match text {
                        "public" => Some(Visibility::Public),
                        "protected" => Some(Visibility::Protected),
                        "private" => Some(Visibility::Private),
                        _ => None,
                    };
                }
            }
        }
        // PHP 默认为 public
        Some(Visibility::Public)
    }

    fn is_static(&self, node: SyntaxNode, _source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "static" {
                    return true;
                }
            }
        }
        false
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let return_type = get_child_by_field(node, "return_type")?;
        let text = get_node_text(return_type, source).trim().to_string();
        if text.is_empty() {
            return None;
        }
        Some(text)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // namespace_use_declaration: use App\Models\User;
        if node.kind() == "namespace_use_declaration" {
            // 查找 name 子节点
            if let Some(name_node) = get_child_by_field(node, "name") {
                let module_name = get_node_text(name_node, source).trim().to_string();
                if !module_name.is_empty() {
                    return Some(ImportInfo {
                        module_name,
                        signature: import_text,
                        handled_refs: false,
                    });
                }
            }
            // 尝试从命名空间声明提取
            if let Some(ns_node) = get_child_by_field(node, "namespace") {
                let module_name = get_node_text(ns_node, source).trim().to_string();
                if !module_name.is_empty() {
                    return Some(ImportInfo {
                        module_name,
                        signature: import_text,
                        handled_refs: false,
                    });
                }
            }
            return None;
        }

        // include/require 表达式: include "file.php"; 或 require 'file.php';
        let mut path = String::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "string" || child.kind() == "encapsed_string" {
                    path = get_node_text(child, source)
                        .trim_matches(|c: char| c == '"' || c == '\'')
                        .to_string();
                    break;
                }
            }
        }
        if path.is_empty() {
            return None;
        }
        Some(ImportInfo {
            module_name: path,
            signature: import_text,
            handled_refs: false,
        })
    }
}