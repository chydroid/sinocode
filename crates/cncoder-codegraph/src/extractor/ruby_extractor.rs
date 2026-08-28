//! Ruby 语言提取器
//!
//! 配置 tree-sitter-ruby 语法树的节点类型映射和 Ruby 特有的提取逻辑：
//! - module 作为接口/mixin 类型
//! - 可见性通过 public/private/protected 方法调用
//! - require_statement / include_statement / prepend_statement 导入解析
//! - 方法必须在类/模块内部

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text, named_children_vec};

/// Ruby 语言提取器
pub struct RubyExtractor;

impl RubyExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RubyExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for RubyExtractor {
    fn function_types(&self) -> &[&str] {
        &["method", "singleton_method"]
    }

    fn class_types(&self) -> &[&str] {
        &["class"]
    }

    fn method_types(&self) -> &[&str] {
        &["method"]
    }

    fn interface_types(&self) -> &[&str] {
        &["module"]
    }

    fn struct_types(&self) -> &[&str] {
        &["class"]
    }

    fn enum_types(&self) -> &[&str] {
        &[]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["constant"]
    }

    fn import_types(&self) -> &[&str] {
        &["require_statement", "include_statement", "prepend_statement"]
    }

    fn call_types(&self) -> &[&str] {
        &["call"]
    }

    fn variable_types(&self) -> &[&str] {
        &["identifier", "constant"]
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
        false
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let params = get_child_by_field(node, "parameters")?;
        let sig = get_node_text(params, source).to_string();
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        let mut current = node.parent();
        while let Some(p) = current {
            // 检查前导兄弟节点中是否有 public/private/protected 调用
            let mut sibling = p.prev_named_sibling();
            while let Some(sib) = sibling {
                if sib.kind() == "call" {
                    let text = get_node_text(sib, source).trim();
                    if text.contains("private") {
                        return Some(Visibility::Private);
                    }
                    if text.contains("protected") {
                        return Some(Visibility::Protected);
                    }
                    if text.contains("public") {
                        return Some(Visibility::Public);
                    }
                }
                sibling = sib.prev_named_sibling();
            }
            current = p.parent();
        }
        // Ruby 默认 public
        Some(Visibility::Public)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        // Ruby: 方法在类内默认 public 即导出
        // 检查是否在 private/protected 之后
        let mut is_private = false;
        let mut current = node.parent();
        while let Some(p) = current {
            let mut sibling = p.prev_named_sibling();
            while let Some(sib) = sibling {
                if sib.kind() == "call" {
                    let text = get_node_text(sib, source).trim();
                    if text.contains("private") {
                        is_private = true;
                        break;
                    }
                    if text.contains("public") {
                        is_private = false;
                    }
                }
                sibling = sib.prev_named_sibling();
            }
            if !is_private {
                break;
            }
            current = p.parent();
        }
        !is_private
    }

    fn is_static(&self, node: SyntaxNode, _source: &str) -> bool {
        // Ruby: singleton_method 定义在 self 上
        if node.kind() == "singleton_method" {
            return true;
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // singleton_method 的 receiver 在 "object" 字段
        if node.kind() == "singleton_method" {
            if let Some(obj) = get_child_by_field(node, "object") {
                let text = get_node_text(obj, source).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }

        // 向上查找 class/module 父节点
        let mut parent = node.parent();
        while let Some(p) = parent {
            match p.kind() {
                "class" | "module" => {
                    return get_child_by_field(p, "name")
                        .map(|n| get_node_text(n, source).to_string());
                }
                _ => {}
            }
            parent = p.parent();
        }
        None
    }

    fn get_return_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> {
        None
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        let module_name = match node.kind() {
            "require_statement" => {
                // require "file" → 提取字符串参数
                named_children_vec(node)
                    .into_iter()
                    .find(|c| c.kind() == "string_content" || c.kind() == "string")
                    .map(|c| {
                        get_node_text(c, source)
                            .trim_matches(|ch: char| ch == '"' || ch == '\'')
                            .to_string()
                    })
                    .unwrap_or_default()
            }
            "include_statement" | "prepend_statement" => {
                // 提取第一个参数（模块名）
                named_children_vec(node)
                    .into_iter()
                    .find(|c| {
                        matches!(
                            c.kind(),
                            "identifier" | "constant" | "scoped_identifier"
                        )
                    })
                    .map(|c| get_node_text(c, source).trim().to_string())
                    .unwrap_or_default()
            }
            _ => String::new(),
        };

        if module_name.is_empty() {
            return None;
        }

        Some(ImportInfo {
            module_name,
            signature: import_text,
            handled_refs: false,
        })
    }

    fn resolve_type_alias_kind(&self, node: SyntaxNode, source: &str) -> Option<NodeKind> {
        if node.kind() == "constant" {
            // 检查是否有赋值（Name = ClassName）
            let text = get_node_text(node, source).trim();
            if text.contains('=') {
                return Some(NodeKind::TypeAlias);
            }
        }
        None
    }
}