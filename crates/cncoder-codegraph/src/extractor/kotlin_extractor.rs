//! Kotlin 语言提取器
//!
//! 配置 tree-sitter-kotlin 语法树的节点类型映射和 Kotlin 特有的提取逻辑：
//! - class_declaration 类声明（含 data class）
//! - interface_declaration 接口声明
//! - function_declaration 函数/方法声明
//! - import_header 导入解析
//! - 可见性修饰符（public/private/protected/internal）

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Kotlin 语言提取器
pub struct KotlinExtractor;

impl KotlinExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for KotlinExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for KotlinExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_declaration"]
    }

    fn class_types(&self) -> &[&str] {
        &["class_declaration"]
    }

    fn method_types(&self) -> &[&str] {
        &["function_declaration"]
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
        &["type_alias"]
    }

    fn import_types(&self) -> &[&str] {
        &["import_header"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_declaration", "property_declaration"]
    }

    fn field_types(&self) -> &[&str] {
        &["class_parameter", "variable_declaration"]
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
            sig.push_str(" -> ");
            sig.push_str(get_node_text(return_type, source));
        }
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    let text = get_node_text(child, source).trim();
                    if text.contains("public") {
                        return Some(Visibility::Public);
                    }
                    if text.contains("private") {
                        return Some(Visibility::Private);
                    }
                    if text.contains("protected") {
                        return Some(Visibility::Protected);
                    }
                    if text.contains("internal") {
                        return Some(Visibility::Internal);
                    }
                }
            }
        }
        // Kotlin 默认 public
        Some(Visibility::Public)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    let text = get_node_text(child, source).trim();
                    // public 和 internal 都是导出的
                    return text.contains("public") || text.contains("internal");
                }
            }
        }
        // 无修饰符默认 public → 导出
        true
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "function_modifier" {
                    let text = get_node_text(child, source).trim();
                    if text.contains("static") {
                        return true;
                    }
                }
                if child.kind() == "keyword" {
                    let text = get_node_text(child, source).trim();
                    if text == "static" {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let mut parent = node.parent();
        while let Some(p) = parent {
            match p.kind() {
                "class_declaration" | "interface_declaration" | "enum_declaration"
                | "object_declaration" | "companion_object" => {
                    return get_child_by_field(p, "name")
                        .map(|n| get_node_text(n, source).to_string());
                }
                _ => {}
            }
            parent = p.parent();
        }
        None
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let rt = get_child_by_field(node, "return_type")?;
        let text = get_node_text(rt, source).trim().to_string();
        if text.is_empty() || text == "Unit" {
            return None;
        }
        Some(text)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // import_header 包含 identifier 或 dotted_identifier 子节点
        let mut module_name = String::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                match child.kind() {
                    "identifier" | "dotted_identifier" | "type_identifier" => {
                        module_name = get_node_text(child, source).trim().to_string();
                        break;
                    }
                    _ => {}
                }
            }
        }

        if module_name.is_empty() {
            // 回退：import 后面的限定名
            let text = get_node_text(node, source).trim();
            if let Some(rest) = text.strip_prefix("import ") {
                // 取根模块名（第一段）
                let first = rest
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !first.is_empty() {
                    module_name = first;
                }
            }
        }

        if module_name.is_empty() {
            return None;
        }

        Some(ImportInfo {
            module_name,
            signature: import_text,
            handled_refs: false,
        })
    }
}