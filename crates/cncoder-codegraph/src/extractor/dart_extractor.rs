//! Dart 语言提取器
//!
//! 配置 tree-sitter-dart 语法树的节点类型映射和 Dart 特有的提取逻辑：
//! - function_declaration / method_declaration / getter_declaration / setter_declaration
//! - class_declaration / enum_declaration / mixin_declaration / extension_declaration
//! - import_directive / export_directive / part_directive 导入解析
//! - _ 前缀表示库私有（可见性检测）
//! - static 方法检测

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Dart 语言提取器
pub struct DartExtractor;

impl DartExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for DartExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for DartExtractor {
    fn function_types(&self) -> &[&str] {
        &[
            "function_declaration",
            "method_declaration",
            "getter_declaration",
            "setter_declaration",
        ]
    }

    fn class_types(&self) -> &[&str] {
        &[
            "class_declaration",
            "enum_declaration",
            "mixin_declaration",
            "extension_declaration",
        ]
    }

    fn method_types(&self) -> &[&str] {
        &["method_declaration", "getter_declaration", "setter_declaration"]
    }

    fn interface_types(&self) -> &[&str] {
        &["class_declaration"]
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
        &["import_directive", "export_directive", "part_directive"]
    }

    fn call_types(&self) -> &[&str] {
        &["invoocation", "call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_declaration", "field_declaration"]
    }

    fn field_types(&self) -> &[&str] {
        &["field_declaration"]
    }

    fn property_types(&self) -> &[&str] {
        &["getter_declaration", "setter_declaration"]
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
        // Dart: 通过名称是否以 _ 开头判断库私有
        if let Some(name_node) = get_child_by_field(node, "name") {
            let name = get_node_text(name_node, source);
            if name.starts_with('_') {
                return Some(Visibility::Private);
            }
        }
        // 也检查修饰符
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifier" {
                    let text = get_node_text(child, source).trim();
                    if text.contains("private") {
                        return Some(Visibility::Private);
                    }
                }
            }
        }
        Some(Visibility::Public)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        // Dart: 非 _ 前缀的名称即为导出
        if let Some(name_node) = get_child_by_field(node, "name") {
            let name = get_node_text(name_node, source);
            if name.starts_with('_') {
                return false;
            }
        }
        true
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifier" {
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
                "class_declaration" | "enum_declaration" | "mixin_declaration"
                | "extension_declaration" => {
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
        if text.is_empty() {
            return None;
        }
        Some(text)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // import_directive / export_directive / part_directive 包含 uri 字段
        if let Some(uri_node) = get_child_by_field(node, "uri") {
            let uri = get_node_text(uri_node, source)
                .trim_matches(|c: char| c == '"' || c == '\'')
                .to_string();
            if !uri.is_empty() {
                // 从 URI 提取包名（如 "package:path/to/file.dart" → "path"）
                let module_name = if let Some(stripped) = uri.strip_prefix("package:") {
                    stripped
                        .split('/')
                        .next()
                        .unwrap_or(stripped)
                        .to_string()
                } else if let Some(stripped) = uri.strip_prefix("dart:") {
                    stripped.to_string()
                } else {
                    uri
                };
                return Some(ImportInfo {
                    module_name,
                    signature: import_text,
                    handled_refs: false,
                });
            }
        }

        // 回退：提取第一个字符串子节点
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "string" || child.kind() == "string_content" {
                    let module_name = get_node_text(child, source)
                        .trim_matches(|c: char| c == '"' || c == '\'')
                        .to_string();
                    if !module_name.is_empty() {
                        return Some(ImportInfo {
                            module_name,
                            signature: import_text,
                            handled_refs: false,
                        });
                    }
                }
            }
        }

        None
    }

    fn resolve_type_alias_kind(&self, node: SyntaxNode, _source: &str) -> Option<NodeKind> {
        if node.kind() == "type_alias" {
            return Some(NodeKind::TypeAlias);
        }
        None
    }
}