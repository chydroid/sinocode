//! Lua 语言提取器
//!
//! 配置 tree-sitter-lua 语法树的节点类型映射和 Lua 特有的提取逻辑：
//! - function_statement 函数声明
//! - require_statement / dofile_statement / loadfile_statement 导入
//! - function_call 函数调用
//! - methods_are_top_level = true（Lua 函数均为顶层）
//! - 无类/接口/结构体/枚举概念

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Lua 语言提取器
pub struct LuaExtractor;

impl LuaExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for LuaExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for LuaExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_statement", "function_call_statement"]
    }

    fn class_types(&self) -> &[&str] {
        &[]
    }

    fn method_types(&self) -> &[&str] {
        &["function_statement"]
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
        &["require_statement", "dofile_statement", "loadfile_statement"]
    }

    fn call_types(&self) -> &[&str] {
        &["function_call"]
    }

    fn variable_types(&self) -> &[&str] {
        &["variable_declaration", "local_variable_declaration"]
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

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let params = get_child_by_field(node, "parameters")?;
        let sig = get_node_text(params, source).to_string();
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        // Lua: local function 为私有，否则为公开
        // 检查函数声明是否在 local_variable_declaration 内
        let mut current = node.parent();
        while let Some(p) = current {
            if p.kind() == "local_variable_declaration" {
                return Some(Visibility::Private);
            }
            current = p.parent();
        }
        // 也检查 function_statement 的直接子节点是否有 "local" 关键字
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "keyword" {
                    let text = get_node_text(child, source).trim();
                    if text == "local" {
                        return Some(Visibility::Private);
                    }
                }
            }
        }
        Some(Visibility::Public)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        // Lua: 非 local 的函数即为导出
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "keyword" {
                    let text = get_node_text(child, source).trim();
                    if text == "local" {
                        return false;
                    }
                }
            }
        }

        // 也检查是否在 local_variable_declaration 内
        let mut current = node.parent();
        while let Some(p) = current {
            if p.kind() == "local_variable_declaration" {
                return false;
            }
            current = p.parent();
        }

        true
    }

    fn is_static(&self, _node: SyntaxNode, _source: &str) -> bool {
        false
    }

    fn is_const(&self, _node: SyntaxNode) -> bool {
        false
    }

    fn get_receiver_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> {
        None
    }

    fn get_return_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> {
        None
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        let module_name = match node.kind() {
            "require_statement" | "dofile_statement" | "loadfile_statement" => {
                // 查找字符串参数
                let found = {
                    let mut result = String::new();
                    let count = node.named_child_count();
                    for i in 0..count {
                        if let Some(child) = node.named_child(i) {
                            if child.kind() == "string" || child.kind() == "string_content" {
                                let text = get_node_text(child, source)
                                    .trim_matches(|c: char| c == '"' || c == '\'')
                                    .to_string();
                                if !text.is_empty() {
                                    let no_ext = text.trim_end_matches(".lua").to_string();
                                    let root = no_ext
                                        .split('.')
                                        .next()
                                        .unwrap_or(&no_ext)
                                        .to_string();
                                    if !root.is_empty() {
                                        result = root;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    result
                };

                if !found.is_empty() {
                    found
                } else {
                    // 回退：从节点文本提取
                    let text = get_node_text(node, source).trim();
                    if let Some(rest) = text.strip_prefix("require ") {
                        rest.trim_matches(|c: char| c == '"' || c == '\'')
                            .split('.')
                            .next()
                            .unwrap_or("")
                            .trim_end_matches(".lua")
                            .to_string()
                    } else if let Some(rest) = text.strip_prefix("dofile ") {
                        rest.trim_matches(|c: char| c == '"' || c == '\'')
                            .trim_end_matches(".lua")
                            .to_string()
                    } else if let Some(rest) = text.strip_prefix("loadfile ") {
                        rest.trim_matches(|c: char| c == '"' || c == '\'')
                            .trim_end_matches(".lua")
                            .to_string()
                    } else {
                        String::new()
                    }
                }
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
}