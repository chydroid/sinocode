//! Swift 语言提取器
//!
//! 配置 tree-sitter-swift 语法树的节点类型映射和 Swift 特有的提取逻辑：
//! - protocol_declaration 接口声明
//! - class_declaration / struct_declaration / enum_declaration
//! - 可见性修饰符（public/open/internal/private/fileprivate）
//! - static/class 方法检测
//! - import_declaration 模块导入

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Swift 语言提取器
pub struct SwiftExtractor;

impl SwiftExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SwiftExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for SwiftExtractor {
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
        &["protocol_declaration"]
    }

    fn struct_types(&self) -> &[&str] {
        &["struct_declaration"]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_declaration"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["typealias_declaration"]
    }

    fn import_types(&self) -> &[&str] {
        &["import_declaration"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_declaration", "constant_declaration"]
    }

    fn field_types(&self) -> &[&str] {
        &["class_variable_declaration", "structured_variable_declaration"]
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
                if child.kind() == "access_level_modifier" {
                    let text = get_node_text(child, source).trim();
                    if text.contains("public") || text.contains("open") {
                        return Some(Visibility::Public);
                    }
                    if text.contains("private") {
                        return Some(Visibility::Private);
                    }
                    if text.contains("fileprivate") {
                        return Some(Visibility::Internal);
                    }
                    if text.contains("internal") {
                        return Some(Visibility::Internal);
                    }
                }
            }
        }
        // Swift 默认 internal
        Some(Visibility::Internal)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "access_level_modifier" {
                    let text = get_node_text(child, source).trim();
                    return text.contains("public") || text.contains("open");
                }
            }
        }
        false
    }

    fn is_static(&self, node: SyntaxNode, _source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "function_modifier" {
                    let text = get_node_text(child, _source).trim();
                    if text.contains("static") || text.contains("class") {
                        return true;
                    }
                }
                // 也检查 function_modifier 字符串中是否含有 static/class
                if child.kind() == "keyword" {
                    let text = get_node_text(child, _source).trim();
                    if text == "static" || text == "class" {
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
                "class_declaration" | "struct_declaration" | "enum_declaration"
                | "protocol_declaration" | "extension_declaration" => {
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
        if text.is_empty() || text == "Void" {
            return None;
        }
        Some(text)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // import_declaration 包含 import_kind 子节点（如 "Swift", "UIKit"）
        let mut module_name = String::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                match child.kind() {
                    "import_kind" | "identifier" | "type_identifier" => {
                        module_name = get_node_text(child, source).trim().to_string();
                        break;
                    }
                    _ => {}
                }
            }
        }

        if module_name.is_empty() {
            // 回退：使用 import 关键字后面的文本
            let text = get_node_text(node, source).trim();
            // 去除 "import " 前缀
            if let Some(rest) = text.strip_prefix("import ") {
                module_name = rest.trim().to_string();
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