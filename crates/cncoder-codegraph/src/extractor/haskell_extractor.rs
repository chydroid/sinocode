//! Haskell 语言提取器
//!
//! 配置 tree-sitter-haskell 语法树的节点类型映射：
//! - `function` / `bind` 顶层函数绑定（`name [patterns] = expr`；有参数的为 function，无参数为 bind）
//! - `signature` / `type_signature` 类型签名
//! - `data_type` 数据类型声明（含 data 构造器）
//! - `class` 类型类（映射为类）
//! - `type_synomym` 类型同义词
//! - `import` 导入语句（field `module` 为被导入模块名）
//!
//! Haskell 各声明的名称均位于 `name` 字段：
//! `function`/`bind`/`signature` 的 `name` 指向 `variable`（函数名），
//! `data_type`/`class`/`type_synomym` 的 `name` 指向 `name`（类型名）。

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Haskell 语言提取器
pub struct HaskellExtractor;

impl HaskellExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for HaskellExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for HaskellExtractor {
    fn function_types(&self) -> &[&str] {
        &["function", "bind"]
    }

    fn class_types(&self) -> &[&str] {
        &["class"]
    }

    fn method_types(&self) -> &[&str] {
        &["function_definition"]
    }

    fn interface_types(&self) -> &[&str] {
        &[]
    }

    fn struct_types(&self) -> &[&str] {
        &["data_type"]
    }

    fn enum_types(&self) -> &[&str] {
        // data 构造器作为字段展示，不作为枚举
        &[]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["type_synomym"]
    }

    fn import_types(&self) -> &[&str] {
        &["import"]
    }

    fn call_types(&self) -> &[&str] {
        &["apply"]
    }

    fn variable_types(&self) -> &[&str] {
        &[]
    }

    fn field_types(&self) -> &[&str] {
        &["data_constructors", "class_declarations"]
    }

    fn property_types(&self) -> &[&str] {
        &[]
    }

    fn name_field(&self) -> &str {
        // Haskell 函数/绑定/签名/数据类型/类型类/同义词的名称均在 `name` 字段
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
        let sig = get_node_text(node, source).trim().to_string();
        if sig.is_empty() {
            None
        } else {
            Some(sig)
        }
    }

    fn get_visibility(&self, _node: SyntaxNode, _source: &str) -> Option<Visibility> {
        Some(Visibility::Public)
    }

    fn is_exported(&self, _node: SyntaxNode, _source: &str) -> bool {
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

    fn resolve_name(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let name = get_child_by_field(node, "name")?;
        let text = get_node_text(name, source).trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        if node.kind() != "import" {
            return None;
        }
        let module_name = get_child_by_field(node, "module")
            .map(|m| get_node_text(m, source).trim().to_string())
            .unwrap_or_default();
        if module_name.is_empty() {
            return None;
        }
        Some(ImportInfo {
            module_name,
            signature: get_node_text(node, source).trim().to_string(),
            handled_refs: false,
        })
    }
}