//! C# 语言提取器
//!
//! 配置 tree-sitter-c-sharp 语法树的节点类型映射和 C# 特有的提取逻辑：
//! - 可见性修饰符（public/private/protected/internal）
//! - 静态方法检测
//! - using_directive 导入解析
//! - 方法必须在类内部

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// C# 语言提取器
pub struct CSharpExtractor;

impl CSharpExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CSharpExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for CSharpExtractor {
    fn function_types(&self) -> &[&str] {
        &["method_declaration", "local_function_statement"]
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
        &["struct_declaration"]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_declaration"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["type_declaration", "record_declaration"]
    }

    fn import_types(&self) -> &[&str] {
        &["using_directive"]
    }

    fn call_types(&self) -> &[&str] {
        &["invocation_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_declaration", "field_declaration"]
    }

    fn field_types(&self) -> &[&str] {
        &["field_declaration"]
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
                if child.kind() == "modifier" {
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
        Some(Visibility::Private)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifier" {
                    let text = get_node_text(child, source).trim();
                    return text.contains("public") || text.contains("protected");
                }
            }
        }
        false
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifier" {
                    let text = get_node_text(child, source).trim();
                    return text.contains("static");
                }
            }
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let mut parent = node.parent();
        while let Some(p) = parent {
            match p.kind() {
                "class_declaration" | "struct_declaration" | "interface_declaration"
                | "enum_declaration" | "record_declaration" => {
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
        if text.is_empty() || text == "void" {
            return None;
        }
        Some(text)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // using_directive 包含 identifier 或 qualified_name 子节点
        let mut module_name = String::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                match child.kind() {
                    "identifier" | "qualified_name" => {
                        module_name = get_node_text(child, source).trim().to_string();
                        break;
                    }
                    _ => {}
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

    fn resolve_type_alias_kind(&self, node: SyntaxNode, _source: &str) -> Option<NodeKind> {
        // record_declaration 解析为 Class
        if node.kind() == "record_declaration" {
            return Some(NodeKind::Class);
        }
        // type_declaration 为类型别名
        if node.kind() == "type_declaration" {
            return Some(NodeKind::TypeAlias);
        }
        None
    }
}