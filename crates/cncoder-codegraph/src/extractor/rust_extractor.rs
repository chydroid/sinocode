//! Rust 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/rust.ts
//!
//! 配置 tree-sitter-rust 语法树的节点类型映射和 Rust 特有的提取逻辑：
//! - 可见性修饰符（pub/pub(crate)/私有）
//! - receiver type（impl 块中方法的所属类型）
//! - 返回类型（Self → self 标记，泛型去参数化）
//! - use 声明的根模块名提取

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text, named_children_vec};

/// Rust 语言提取器
pub struct RustExtractor;

impl RustExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RustExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for RustExtractor {
    fn function_types(&self) -> &[&str] {
        // function_signature_item 是 trait 方法声明（无函数体）
        &["function_item", "function_signature_item"]
    }

    fn class_types(&self) -> &[&str] {
        &[] // Rust 使用 impl 块而非 class
    }

    fn method_types(&self) -> &[&str] {
        &["function_item", "function_signature_item"]
    }

    fn interface_types(&self) -> &[&str] {
        &["trait_item"]
    }

    fn struct_types(&self) -> &[&str] {
        &["struct_item"]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_item"]
    }

    fn enum_member_types(&self) -> &[&str] {
        &["enum_variant"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &["type_item"]
    }

    fn import_types(&self) -> &[&str] {
        &["use_declaration"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["let_declaration", "const_item", "static_item"]
    }

    fn field_types(&self) -> &[&str] {
        &["field_declaration"]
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

    fn interface_kind(&self) -> NodeKind {
        NodeKind::Trait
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

    fn is_async(&self, node: SyntaxNode) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "async" {
                    return true;
                }
            }
        }
        false
    }

    fn get_visibility(&self, node: SyntaxNode, _source: &str) -> Option<Visibility> {
        // visibility_modifier 子节点存在即表示 pub（含 pub(crate) 等变体）
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    return Some(Visibility::Public);
                }
            }
        }
        // Rust 默认私有
        Some(Visibility::Private)
    }

    fn is_exported(&self, node: SyntaxNode, _source: &str) -> bool {
        // pub 关键字表示导出：存在 visibility_modifier 子节点即为 pub
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "visibility_modifier" {
                    return true;
                }
            }
        }
        false
    }

    fn is_const(&self, node: SyntaxNode) -> bool {
        matches!(node.kind(), "const_item" | "static_item")
    }

    fn is_static(&self, _node: SyntaxNode, _source: &str) -> bool {
        // Rust 没有静态方法概念，static_item 是静态变量
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // 向上查找 impl_item 父节点
        let mut parent = node.parent();
        while let Some(p) = parent {
            if p.kind() == "impl_item" {
                return extract_impl_type(p, source);
            }
            parent = p.parent();
        }
        None
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let mut rt = get_child_by_field(node, "return_type")?;
        // 解引用 reference_type: &Foo → Foo
        if rt.kind() == "reference_type" {
            let inner = named_children_vec(rt).into_iter().find(|c| {
                matches!(
                    c.kind(),
                    "type_identifier" | "scoped_type_identifier" | "generic_type"
                )
            });
            if let Some(inner_node) = inner {
                rt = inner_node;
            }
        }
        // 基本类型和单元类型无返回类型引用
        if matches!(
            rt.kind(),
            "primitive_type" | "unit_type" | "tuple_type"
        ) {
            return None;
        }
        let text = get_node_text(rt, source).trim();
        // 去除泛型参数: Vec<Foo> → Vec
        let text = if let Some(idx) = text.find('<') {
            &text[..idx]
        } else {
            text
        };
        // 取最后一段限定名: a::b::Foo → Foo
        let last = text.rsplit("::").next()?.trim();
        if last.is_empty() || !is_valid_identifier(last) {
            return None;
        }
        // Self → self 标记（在解析时映射到 impl 的类型）
        Some(if last == "Self" { "self".to_string() } else { last.to_string() })
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // 查找 use 的参数（scoped_use_list / scoped_identifier / use_list / identifier）
        let use_arg = named_children_vec(node).into_iter().find(|c| {
            matches!(
                c.kind(),
                "scoped_use_list"
                    | "scoped_identifier"
                    | "use_list"
                    | "identifier"
                    | "crate"
                    | "self"
            )
        });

        let use_arg = use_arg?;
        let module_name = get_root_module(use_arg, source);

        Some(ImportInfo {
            module_name,
            signature: import_text,
            handled_refs: false,
        })
    }
}

/// 从 impl_item 提取实现类型名
///
/// `impl Type { ... }` → Type
/// `impl Trait for Type { ... }` → Type（for 后面的类型）
/// `impl<T> MyStruct<T> { ... }` → MyStruct
fn extract_impl_type(impl_node: SyntaxNode, source: &str) -> Option<String> {
    let children = named_children_vec(impl_node);

    // 查找所有直接的 type_identifier 子节点（不含嵌套在 scoped 路径中的）
    let type_idents: Vec<SyntaxNode> = children
        .iter()
        .copied()
        .filter(|c| c.kind() == "type_identifier")
        .collect();

    if !type_idents.is_empty() {
        // 最后一个 type_identifier 总是实现类型
        // `impl Trait for Type` → 第一个是 Trait，最后一个是 Type
        let type_node = type_idents.last()?;
        return Some(get_node_text(*type_node, source).trim().to_string());
    }

    // 处理泛型: impl<T> MyStruct<T> { ... }
    let generic_type = children
        .iter()
        .copied()
        .find(|c| c.kind() == "generic_type");
    if let Some(gt) = generic_type {
        let inner = named_children_vec(gt)
            .into_iter()
            .find(|c| c.kind() == "type_identifier");
        if let Some(inner_node) = inner {
            return Some(get_node_text(inner_node, source).trim().to_string());
        }
    }

    None
}

/// 递归提取 scoped_identifier 的根模块名
///
/// `std::collections::HashMap` → `std`
/// `crate::module::Item` → `crate`
/// `self::module::Item` → `self`
fn get_root_module(scoped_node: SyntaxNode, source: &str) -> String {
    let first_child = match scoped_node.named_child(0) {
        Some(c) => c,
        None => return get_node_text(scoped_node, source).trim().to_string(),
    };

    match first_child.kind() {
        "identifier" | "crate" | "super" | "self" => {
            get_node_text(first_child, source).trim().to_string()
        }
        "scoped_identifier" => get_root_module(first_child, source),
        _ => get_node_text(first_child, source).trim().to_string(),
    }
}

/// 检查字符串是否为合法标识符
fn is_valid_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.chars().next().unwrap().is_alphabetic()
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}
