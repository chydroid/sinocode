//! Java 语言提取器
//!
//! 配置 tree-sitter-java 语法树的节点类型映射和 Java 特有的提取逻辑：
//! - class_declaration 类声明
//! - interface_declaration 接口声明
//! - enum_declaration 枚举声明
//! - method_declaration / constructor_declaration 方法
//! - field_declaration 字段
//! - import_declaration 导入语句
//! - 可见性修饰符（public/private/protected）
//! - 注解（@Override, @Deprecated 等）

use regex::Regex;
use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text};

/// Java 语言提取器
pub struct JavaExtractor;

impl JavaExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for JavaExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for JavaExtractor {
    fn function_types(&self) -> &[&str] {
        &[] // Java 没有顶层函数，只有方法
    }

    fn class_types(&self) -> &[&str] {
        &["class_declaration"]
    }

    fn method_types(&self) -> &[&str] {
        &["method_declaration", "constructor_declaration"]
    }

    fn interface_types(&self) -> &[&str] {
        &["interface_declaration"]
    }

    fn struct_types(&self) -> &[&str] {
        &[] // Java 没有 struct
    }

    fn enum_types(&self) -> &[&str] {
        &["enum_declaration"]
    }

    fn enum_member_types(&self) -> &[&str] {
        &["enum_constant"]
    }

    fn type_alias_types(&self) -> &[&str] {
        &[] // Java 没有类型别名
    }

    fn import_types(&self) -> &[&str] {
        &["import_declaration"]
    }

    fn call_types(&self) -> &[&str] {
        &["method_invocation"]
    }

    fn variable_types(&self) -> &[&str] {
        &["field_declaration", "local_variable_declaration"]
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
        let params = get_child_by_field(node, "parameters")?;
        let mut sig = get_node_text(params, source).to_string();
        if let Some(ret_type) = get_child_by_field(node, "type") {
            sig.push_str(" -> ");
            sig.push_str(get_node_text(ret_type, source));
        }
        Some(sig)
    }

    fn get_visibility(&self, node: SyntaxNode, source: &str) -> Option<Visibility> {
        // 扫描 modifiers 子节点
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifiers" {
                    let mod_text = get_node_text(child, source);
                    if mod_text.contains("private") {
                        return Some(Visibility::Private);
                    }
                    if mod_text.contains("protected") {
                        return Some(Visibility::Protected);
                    }
                    if mod_text.contains("public") {
                        return Some(Visibility::Public);
                    }
                    // 默认包级别可见性
                    return Some(Visibility::Internal);
                }
            }
        }
        // 无修饰符 → 包级别可见性
        Some(Visibility::Internal)
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifiers" {
                    let mod_text = get_node_text(child, source);
                    return mod_text.contains("public");
                }
            }
        }
        false
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        let count = node.child_count();
        for i in 0..count {
            if let Some(child) = node.child(i) {
                if child.kind() == "modifiers" {
                    let mod_text = get_node_text(child, source);
                    return mod_text.contains("static");
                }
            }
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // 向上查找 class_declaration/interface_declaration/enum_declaration 父节点
        let mut parent = node.parent();
        while let Some(p) = parent {
            match p.kind() {
                "class_declaration" | "interface_declaration" | "enum_declaration" => {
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
        let ret_type = get_child_by_field(node, "type")?;
        let text = get_node_text(ret_type, source).trim().to_string();
        if text.is_empty() || text == "void" {
            return None;
        }
        // 提取简单类型名：去除泛型参数和数组标记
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

        // 查找 scoped_identifier（如 java.util.List）或 identifier（如 List）
        let mut module_name = String::new();
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                match child.kind() {
                    "scoped_identifier" | "identifier" => {
                        module_name = get_node_text(child, source).trim().to_string();
                        break;
                    }
                    _ => {}
                }
            }
        }

        if module_name.is_empty() {
            // 回退：查找 asterisk 通配符导入（import java.util.*;）
            for i in 0..count {
                if let Some(child) = node.named_child(i) {
                    if child.kind() == "scoped_identifier" {
                        // 获取通配符导入的前缀
                        module_name = get_node_text(child, source).trim().to_string();
                        if let Some(dot_pos) = module_name.rfind('.') {
                            module_name = module_name[..dot_pos].to_string();
                        }
                        break;
                    }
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

    fn extract_variables(&self, node: SyntaxNode, source: &str) -> Vec<super::trait_def::VariableInfo> {
        let mut variables = Vec::new();

        // field_declaration: `private int x, y;`
        // 需要提取每个 declarator 的名称
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "variable_declarator" {
                    if let Some(name_node) = get_child_by_field(child, "name") {
                        let name = get_node_text(name_node, source).to_string();
                        if !name.is_empty() {
                            let is_final = {
                                let mut final_found = false;
                                let pc = node.child_count();
                                for j in 0..pc {
                                    if let Some(c) = node.child(j) {
                                        if c.kind() == "modifiers" {
                                            let mt = get_node_text(c, source);
                                            if mt.contains("final") {
                                                final_found = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                                final_found
                            };

                            let kind = if is_final {
                                NodeKind::Constant
                            } else {
                                NodeKind::Field
                            };

                            let signature = get_node_text(node, source)
                                .trim()
                                .lines()
                                .next()
                                .map(|s| s.to_string());

                            variables.push(super::trait_def::VariableInfo {
                                name,
                                kind,
                                signature,
                                delegate_to_function: false,
                            });
                        }
                    }
                }
            }
        }

        // local_variable_declaration: 方法内的局部变量
        if node.kind() == "local_variable_declaration" {
            let name = self.extract_name_impl(node, source);
            if !name.is_empty() && name != "<anonymous>" {
                let is_final = {
                    let mut final_found = false;
                    let pc = node.child_count();
                    for j in 0..pc {
                        if let Some(c) = node.child(j) {
                            if c.kind() == "modifiers" {
                                let mt = get_node_text(c, source);
                                if mt.contains("final") {
                                    final_found = true;
                                    break;
                                }
                            }
                        }
                    }
                    final_found
                };

                let kind = if is_final {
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

        variables
    }

    fn resolve_name(&self, node: SyntaxNode, source: &str) -> Option<String> {
        Some(self.extract_name_impl(node, source))
    }

    fn is_async(&self, _node: SyntaxNode) -> bool {
        false // Java 没有 async 关键字
    }

    fn is_const(&self, _node: SyntaxNode) -> bool {
        // Java 的 final 变量通过 extract_variables 处理
        false
    }
}

impl JavaExtractor {
    /// 提取符号名称的内部实现
    fn extract_name_impl(&self, node: SyntaxNode, source: &str) -> String {
        if let Some(name_node) = get_child_by_field(node, "name") {
            let text = get_node_text(name_node, source).to_string();
            if !text.is_empty() {
                return text;
            }
        }

        // 回退到第一个 identifier 子节点
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "identifier" {
                    return get_node_text(child, source).to_string();
                }
            }
        }

        "<anonymous>".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extractor::engine::ExtractionEngine;

    #[test]
    fn test_extract_java_class() {
        let engine = ExtractionEngine::new();
        let source = r#"
public class HelloWorld {
    private String message;

    public HelloWorld(String message) {
        this.message = message;
    }

    public void greet() {
        System.out.println(message);
    }
}
"#;
        let result = engine.extract_file("HelloWorld.java", source);

        assert!(result.errors.is_empty(), "Should have no errors: {:?}", result.errors);

        let class_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class)
            .expect("Should have a class node");
        assert_eq!(class_node.name, "HelloWorld");
        assert!(class_node.is_exported);
    }

    #[test]
    fn test_extract_java_interface() {
        let engine = ExtractionEngine::new();
        let source = r#"
public interface Drawable {
    void draw();
    double getArea();
}
"#;
        let result = engine.extract_file("Drawable.java", source);

        let interface_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Interface)
            .expect("Should have an interface node");
        assert_eq!(interface_node.name, "Drawable");

        let methods: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .collect();
        assert_eq!(methods.len(), 2);
    }

    #[test]
    fn test_extract_java_enum() {
        let engine = ExtractionEngine::new();
        let source = r#"
public enum Day {
    MONDAY,
    TUESDAY,
    WEDNESDAY
}
"#;
        let result = engine.extract_file("Day.java", source);

        let enum_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Enum)
            .expect("Should have an enum node");
        assert_eq!(enum_node.name, "Day");

        let members: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::EnumMember)
            .collect();
        assert_eq!(members.len(), 3);
    }

    #[test]
    fn test_extract_java_import() {
        let engine = ExtractionEngine::new();
        let source = r#"
import java.util.List;
import java.util.ArrayList;
"#;
        let result = engine.extract_file("Test.java", source);

        let imports: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .collect();
        assert!(!imports.is_empty());
    }
}