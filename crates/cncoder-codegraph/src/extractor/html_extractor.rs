//! HTML 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/html.ts
//!
//! 配置 tree-sitter-html 语法树的节点类型映射和 HTML 特有的提取逻辑：
//! - HTML 元素节点（element_node）作为组件提取
//! - script/style/template 元素
//! - 导入/链接元素（import、link_element）
//! - 属性作为参数提取

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// HTML 语言提取器
pub struct HtmlExtractor;

impl HtmlExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for HtmlExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for HtmlExtractor {
    fn function_types(&self) -> &[&str] {
        &["element_node", "script_element", "style_element", "template_element"]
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
        &["import", "link_element"]
    }

    fn call_types(&self) -> &[&str] {
        &[]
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
        "tag_name"
    }

    fn body_field(&self) -> &str {
        "children"
    }

    fn params_field(&self) -> &str {
        "start_tag"
    }

    fn return_field(&self) -> Option<&str> {
        None
    }

    fn methods_are_top_level(&self) -> bool {
        false
    }

    fn is_exported(&self, _node: SyntaxNode, _source: &str) -> bool {
        true
    }

    fn get_visibility(&self, _node: SyntaxNode, _source: &str) -> Option<Visibility> {
        None
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // HTML: <div class="foo"> → div <div class="foo">
        let tag_name = get_child_by_field(node, "tag_name")?;
        let start_tag = get_child_by_field(node, "start_tag");
        let mut sig = get_node_text(tag_name, source).to_string();
        if let Some(st) = start_tag {
            let st_text = get_node_text(st, source).trim().to_string();
            if !st_text.is_empty() && st_text != sig {
                sig.push(' ');
                sig.push_str(&st_text);
            }
        }
        Some(sig)
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // import 节点: @import url("...");
        if node.kind() == "import" {
            let count = node.named_child_count();
            for i in 0..count {
                if let Some(child) = node.named_child(i) {
                    if child.kind() == "uri" || child.kind() == "string" {
                        let path = get_node_text(child, source)
                            .trim_matches(|c: char| c == '"' || c == '\'')
                            .to_string();
                        if !path.is_empty() {
                            return Some(ImportInfo {
                                module_name: path,
                                signature: import_text,
                                handled_refs: false,
                            });
                        }
                    }
                }
            }
            return None;
        }

        // link_element: <link href="..." rel="...">
        if node.kind() == "link_element" {
            let start_tag = get_child_by_field(node, "start_tag")?;
            let tag_text = get_node_text(start_tag, source);
            // 简单提取 href 属性
            if let Some(href_start) = tag_text.find("href") {
                let rest = &tag_text[href_start..];
                if let Some(quote_pos) = rest.find('"') {
                    let after_quote = &rest[quote_pos + 1..];
                    if let Some(end_quote) = after_quote.find('"') {
                        let path = after_quote[..end_quote].to_string();
                        if !path.is_empty() {
                            return Some(ImportInfo {
                                module_name: path,
                                signature: import_text,
                                handled_refs: false,
                            });
                        }
                    }
                }
            }
            return None;
        }

        None
    }
}