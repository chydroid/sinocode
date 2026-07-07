//! TypeScript/JavaScript 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/typescript.ts
//!
//! 配置 tree-sitter-typescript 语法树的节点类型映射和 TS/JS 特有的提取逻辑：
//! - export 关键字检测（向上查找 export_statement 祖先）
//! - 可见性修饰符（public/private/protected accessibility_modifier）
//! - const/let/var 声明区分
//! - import 语句的模块路径提取

use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// TypeScript 语言提取器
pub struct TypeScriptExtractor {
    /// 是否为 JavaScript 模式（JS 不支持类型注解等）
    is_javascript: bool,
}

impl TypeScriptExtractor {
    /// 创建 TypeScript 提取器
    pub fn new() -> Self {
        Self { is_javascript: false }
    }

    /// 创建 JavaScript 提取器
    pub fn new_javascript() -> Self {
        Self { is_javascript: true }
    }
}

impl Default for TypeScriptExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for TypeScriptExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_declaration", "arrow_function", "function_expression"]
    }

    fn class_types(&self) -> &[&str] {
        &["class_declaration", "abstract_class_declaration"]
    }

    fn method_types(&self) -> &[&str] {
        &["method_definition", "public_field_definition"]
    }

    fn interface_types(&self) -> &[&str] {
        if self.is_javascript {
            &[]
        } else {
            &["interface_declaration"]
        }
    }

    fn struct_types(&self) -> &[&str] {
        &[]
    }

    fn enum_types(&self) -> &[&str] {
        if self.is_javascript {
            &[]
        } else {
            &["enum_declaration"]
        }
    }

    fn enum_member_types(&self) -> &[&str] {
        &["property_identifier", "enum_assignment"]
    }

    fn type_alias_types(&self) -> &[&str] {
        if self.is_javascript {
            &[]
        } else {
            &["type_alias_declaration"]
        }
    }

    fn import_types(&self) -> &[&str] {
        &["import_statement"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["lexical_declaration", "variable_declaration"]
    }

    fn field_types(&self) -> &[&str] {
        &["field_definition"]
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
        if self.is_javascript {
            None
        } else {
            Some("return_type")
        }
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let params = get_child_by_field(node, "parameters")?;
        let mut sig = get_node_text(params, source).to_string();
        if let Some(return_type) = get_child_by_field(node, "return_type") {
            let rt_text = get_node_text(return_type, source);
            let rt_text = rt_text.trim_start_matches(':').trim();
            if !rt_text.is_empty() {
                sig.push_str(": ");
                sig.push_str(rt_text);
            }
        }
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "accessibility_modifier" {
                    let text = get_node_text(child, source).trim();
                    return match text {
                        "public" => Some(Visibility::Public),
                        "private" => Some(Visibility::Private),
                        "protected" => Some(Visibility::Protected),
                        _ => None,
                    };
                }
            }
        }
        None
    }

    fn is_exported(&self, node: SyntaxNode, _source: &str) -> bool {
        // 向上查找 export_statement 祖先
        // 处理深层嵌套：`export const X = () => { ... }` 中 arrow_function 在 export_statement 下 3 层
        let mut current = node.parent();
        while let Some(parent) = current {
            if parent.kind() == "export_statement" {
                return true;
            }
            current = parent.parent();
        }
        false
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

    fn is_const(&self, node: SyntaxNode) -> bool {
        // lexical_declaration: const/let
        // variable_declaration: var
        if node.kind() == "lexical_declaration" {
            let count = node.child_count();
            for i in 0..count {
                if let Some(child) = node.child(i) {
                    if child.kind() == "const" {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let source_field = get_child_by_field(node, "source")?;
        let module_name = get_node_text(source_field, source)
            .trim()
            .trim_matches(|c: char| c == '"' || c == '\'')
            .to_string();
        if module_name.is_empty() {
            return None;
        }
        Some(ImportInfo {
            module_name,
            signature: get_node_text(node, source).trim().to_string(),
            handled_refs: false,
        })
    }

    fn extract_variables(&self, node: SyntaxNode, source: &str) -> Vec<super::trait_def::VariableInfo> {
        // lexical_declaration / variable_declaration → variable_declarator 子节点
        let mut result = Vec::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "variable_declarator" {
                    let name_node = match get_child_by_field(child, "name") {
                        Some(n) => n,
                        None => continue,
                    };
                    let name = get_node_text(name_node, source).trim().to_string();
                    if name.is_empty() {
                        continue;
                    }

                    // 检查值是否为箭头函数/函数表达式
                    let value_node = get_child_by_field(child, "value");
                    let delegate_to_function = value_node
                        .map(|v| matches!(v.kind(), "arrow_function" | "function_expression"))
                        .unwrap_or(false);

                    let kind = if self.is_const(node) {
                        NodeKind::Constant
                    } else {
                        NodeKind::Variable
                    };

                    result.push(super::trait_def::VariableInfo {
                        name,
                        kind,
                        signature: None,
                        delegate_to_function,
                    });
                }
            }
        }
        result
    }
}
