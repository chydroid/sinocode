//! C/C++ 语言提取器
//!
//! 配置 tree-sitter-c 和 tree-sitter-cpp 语法树的节点类型映射
//! 以及 C/C++ 特有的提取逻辑：
//! - function_definition 函数定义
//! - class_specifier 类声明（C++）
//! - struct_specifier 结构体声明
//! - enum_specifier 枚举声明
//! - field_declaration 字段声明
//! - preproc_include 预处理包含指令
//! - 可见性（public/private/protected，C++）
//! - 命名空间

use regex::Regex;
use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// C/C++ 语言提取器
pub struct CExtractor {
    /// 是否为 C++ 模式（否则为 C 模式）
    is_cpp: bool,
}

impl CExtractor {
    pub fn new() -> Self {
        Self { is_cpp: true }
    }

    pub fn new_c() -> Self {
        Self { is_cpp: false }
    }
}

impl Default for CExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for CExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_definition"]
    }

    fn class_types(&self) -> &[&str] {
        if self.is_cpp {
            &["class_specifier"]
        } else {
            &[]
        }
    }

    fn method_types(&self) -> &[&str] {
        // C++ 方法也是 function_definition，通过 scope 区分
        &["function_definition"]
    }

    fn interface_types(&self) -> &[&str] {
        &[] // C/C++ 没有原生 interface
    }

    fn struct_types(&self) -> &[&str] {
        &["struct_specifier"]
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_specifier"]
    }

    fn enum_member_types(&self) -> &[&str] {
        &["enumerator"]
    }

    fn type_alias_types(&self) -> &[&str] {
        if self.is_cpp {
            &["type_definition", "using_declaration", "alias_declaration"]
        } else {
            &["type_definition"]
        }
    }

    fn import_types(&self) -> &[&str] {
        &["preproc_include"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["declaration"]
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
        Some("type")
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // function_declarator 包含函数名和参数
        let declarator = get_child_by_field(node, "declarator")?;
        let params = get_child_by_field(declarator, "parameters")?;
        let mut sig = get_node_text(params, source).to_string();
        if let Some(ret_type) = get_child_by_field(node, "type") {
            let rt = get_node_text(ret_type, source).trim().to_string();
            sig.push_str(" -> ");
            sig.push_str(&rt);
        }
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        if !self.is_cpp {
            return None;
        }

        // 向上查找 access_specifier（public:/private:/protected:）
        let mut parent = node.parent();
        while let Some(p) = parent {
            if p.kind() == "access_specifier" {
                let text = get_node_text(p, source);
                if text.contains("public") {
                    return Some(Visibility::Public);
                }
                if text.contains("protected") {
                    return Some(Visibility::Protected);
                }
                if text.contains("private") {
                    return Some(Visibility::Private);
                }
            }
            parent = p.parent();
        }

        // C++ struct 默认 public，class 默认 private
        let mut grandparent = node.parent();
        while let Some(p) = grandparent {
            if p.kind() == "class_specifier" {
                return Some(Visibility::Private);
            }
            if p.kind() == "struct_specifier" {
                return Some(Visibility::Public);
            }
            grandparent = p.parent();
        }

        None
    }

    fn is_exported(&self, _node: SyntaxNode, _source: &str) -> bool {
        // C/C++ 默认全局可见，通过 header 导出
        true
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        // 检查 storage_class_specifier 中是否有 static
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "storage_class_specifier" {
                    let text = get_node_text(child, source);
                    if text.contains("static") {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // 向上查找 class_specifier 或 struct_specifier 父节点
        let mut parent = node.parent();
        while let Some(p) = parent {
            if p.kind() == "class_specifier" || p.kind() == "struct_specifier" {
                return get_child_by_field(p, "name")
                    .map(|n| get_node_text(n, source).to_string());
            }
            parent = p.parent();
        }
        None
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let ret_type = get_child_by_field(node, "type")?;
        let text = get_node_text(ret_type, source).trim().to_string();
        if text.is_empty() || text == "void" {
            return None;
        }
        // 提取简单类型名：去除指针、引用、const 等修饰
        let re = Regex::new(r"([A-Za-z_]\w*)").ok()?;
        let caps = re.captures(&text)?;
        let type_name = caps.get(1)?.as_str().to_string();
        if type_name.is_empty() {
            None
        } else {
            Some(type_name)
        }
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        // #include <stdio.h> 或 #include "myheader.h"
        // 提取尖括号或双引号内的文件名
        let re = Regex::new(r#"#include\s*[<"]([^>"]+)[>"]"#).ok()?;
        let caps = re.captures(&import_text)?;
        let module_name = caps.get(1)?.as_str().to_string();

        if module_name.is_empty() {
            return None;
        }

        // 提取文件名（不含路径）作为模块名
        let short_name = module_name
            .rsplit('/')
            .next()
            .unwrap_or(&module_name)
            .rsplit('.')
            .next()
            .unwrap_or(&module_name)
            .to_string();

        Some(ImportInfo {
            module_name: short_name,
            signature: import_text,
            handled_refs: false,
        })
    }

    fn extract_variables(&self, node: SyntaxNode, source: &str) -> Vec<super::trait_def::VariableInfo> {
        // declaration 可能包含多个声明符: int a, b, c;
        let mut variables = Vec::new();

        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "init_declarator" || child.kind() == "declarator" {
                    if let Some(name_node) = get_child_by_field(child, "declarator") {
                        // 嵌套 declarator
                        let name = get_node_text(name_node, source).to_string();
                        if !name.is_empty() && is_valid_c_identifier(&name) {
                            variables.push(super::trait_def::VariableInfo {
                                name,
                                kind: NodeKind::Variable,
                                signature: None,
                                delegate_to_function: false,
                            });
                        }
                    }
                    if let Some(name_node) = get_child_by_field(child, "name") {
                        let name = get_node_text(name_node, source).to_string();
                        if !name.is_empty() && is_valid_c_identifier(&name) {
                            let is_const = {
                                let mut const_found = false;
                                let pc = node.child_count();
                                for j in 0..pc {
                                    if let Some(c) = node.child(j) {
                                        if c.kind() == "type_qualifier" {
                                            let qt = get_node_text(c, source);
                                            if qt == "const" {
                                                const_found = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                                const_found
                            };

                            let kind = if is_const {
                                NodeKind::Constant
                            } else {
                                NodeKind::Variable
                            };

                            variables.push(super::trait_def::VariableInfo {
                                name,
                                kind,
                                signature: None,
                                delegate_to_function: false,
                            });
                        }
                    }
                }
            }
        }

        variables
    }

    fn resolve_name(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // function_definition: name 在 declarator 子节点中
        if node.kind() == "function_definition" {
            if let Some(declarator) = get_child_by_field(node, "declarator") {
                // function_declarator 或 pointer_declarator
                let name = match declarator.kind() {
                    "function_declarator" => {
                        get_child_by_field(declarator, "declarator")
                            .or_else(|| get_child_by_field(declarator, "name"))
                            .map(|n| get_node_text(n, source).to_string())
                    }
                    "pointer_declarator" => {
                        get_child_by_field(declarator, "declarator")
                            .map(|n| get_node_text(n, source).to_string())
                    }
                    "field_identifier" | "identifier" => {
                        Some(get_node_text(declarator, source).to_string())
                    }
                    _ => None,
                };

                if let Some(n) = name {
                    if !n.is_empty() && is_valid_c_identifier(&n) {
                        return Some(n);
                    }
                }
            }
        }

        // 默认：使用 name 字段
        if let Some(name_node) = get_child_by_field(node, "name") {
            let text = get_node_text(name_node, source).to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }

        None
    }

    fn is_async(&self, _node: SyntaxNode) -> bool {
        false // C/C++ 没有 async 关键字
    }

    fn is_const(&self, node: SyntaxNode) -> bool {
        // 检查是否有 type_qualifier::const 子节点
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "type_qualifier" {
                    // 无法获取文本，检查子节点类型
                    return true; // 有 type_qualifier 就假定是 const
                }
            }
        }
        false
    }
}

/// 检查是否为合法的 C/C++ 标识符
fn is_valid_c_identifier(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let first = s.chars().next().unwrap();
    if !first.is_alphabetic() && first != '_' {
        return false;
    }
    s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extractor::engine::ExtractionEngine;

    #[test]
    fn test_extract_c_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
int add(int a, int b) {
    return a + b;
}

void greet(const char* name) {
    printf("Hello, %s!\n", name);
}
"#;
        let result = engine.extract_file("test.c", source);

        assert!(result.errors.is_empty(), "Should have no errors: {:?}", result.errors);

        let functions: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Function)
            .collect();
        assert!(!functions.is_empty(), "Should have functions: {:?}", result.nodes);

        let names: Vec<_> = functions.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"add"));
        assert!(names.contains(&"greet"));
    }

    #[test]
    fn test_extract_c_struct() {
        let engine = ExtractionEngine::new();
        let source = r#"
struct Point {
    int x;
    int y;
};
"#;
        let result = engine.extract_file("test.c", source);

        let struct_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct)
            .expect("Should have a struct node");
        assert_eq!(struct_node.name, "Point");

        let fields: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Field)
            .collect();
        assert_eq!(fields.len(), 2, "Should have 2 fields: {:?}", fields);
    }

    #[test]
    fn test_extract_cpp_class() {
        let engine = ExtractionEngine::new();
        let source = r#"
class Counter {
private:
    int value;

public:
    Counter() : value(0) {}

    void increment() {
        value++;
    }

    int getValue() const {
        return value;
    }
};
"#;
        let result = engine.extract_file("test.cpp", source);

        let class_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class)
            .expect("Should have a class node");
        assert_eq!(class_node.name, "Counter");

        let methods: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .collect();
        assert!(!methods.is_empty(), "Should have methods: {:?}", result.nodes);
    }

    #[test]
    fn test_extract_c_include() {
        let engine = ExtractionEngine::new();
        let source = r#"
#include <stdio.h>
#include <stdlib.h>
"#;
        let result = engine.extract_file("test.c", source);

        let imports: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .collect();
        assert!(!imports.is_empty(), "Should have includes: {:?}", imports);
    }

    #[test]
    fn test_extract_c_enum() {
        let engine = ExtractionEngine::new();
        let source = r#"
enum Color {
    RED,
    GREEN,
    BLUE
};
"#;
        let result = engine.extract_file("test.c", source);

        let enum_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Enum)
            .expect("Should have an enum node");
        assert_eq!(enum_node.name, "Color");

        let members: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::EnumMember)
            .collect();
        assert_eq!(members.len(), 3);
    }
}