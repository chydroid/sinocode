//! Python 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/python.ts
//!
//! 配置 tree-sitter-python 语法树的节点类型映射和 Python 特有的提取逻辑：
//! - async 关键字（前驱兄弟节点检测）
//! - @staticmethod 装饰器检测
//! - from ... import 语句的模块名提取
//! - 函数定义在类内自动作为方法提取

use tree_sitter::Node as SyntaxNode;

use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text, get_preceding_docstring};

/// Python 语言提取器
pub struct PythonExtractor;

impl PythonExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PythonExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for PythonExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_definition"]
    }

    fn class_types(&self) -> &[&str] {
        &["class_definition"]
    }

    fn method_types(&self) -> &[&str] {
        // Python 方法就是类内的函数定义
        &["function_definition"]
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
        &["import_statement", "import_from_statement"]
    }

    fn call_types(&self) -> &[&str] {
        &["call"]
    }

    fn variable_types(&self) -> &[&str] {
        &["assignment"]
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

    /// Python docstring 是函数/类体内第一条语句（字符串表达式），而非前导注释。
    /// 优先从体内提取；若无，回退到前导 `#` 注释。
    fn get_docstring(&self, node: SyntaxNode, source: &str) -> Option<String> {
        if let Some(body) = get_child_by_field(node, "body") {
            // body 的第一个命名子节点应为 expression_statement，内含 string
            if let Some(first_stmt) = body.named_child(0) {
                if first_stmt.kind() == "expression_statement" {
                    if let Some(string_node) = first_stmt.named_child(0) {
                        if string_node.kind() == "string" {
                            let raw = get_node_text(string_node, source);
                            return Some(clean_python_docstring(raw));
                        }
                    }
                }
            }
        }
        get_preceding_docstring(node, source)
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
        // Python async 是 function_definition 的前驱兄弟
        if let Some(prev) = node.prev_sibling() {
            return prev.kind() == "async";
        }
        false
    }

    fn is_static(&self, node: SyntaxNode, source: &str) -> bool {
        // 检查前驱命名兄弟是否为 @staticmethod 装饰器
        if let Some(prev) = node.prev_named_sibling() {
            if prev.kind() == "decorator" {
                let text = get_node_text(prev, source);
                return text.contains("staticmethod");
            }
        }
        false
    }

    fn extract_import(&self, node: SyntaxNode, source: &str) -> Option<ImportInfo> {
        let import_text = get_node_text(node, source).trim().to_string();

        if node.kind() == "import_from_statement" {
            let module_node = get_child_by_field(node, "module_name")?;
            let module_name = get_node_text(module_node, source).trim().to_string();
            if module_name.is_empty() {
                return None;
            }
            return Some(ImportInfo {
                module_name,
                signature: import_text,
                handled_refs: false,
            });
        }

        // import_statement 的通用回退（创建多个 import 的情况由引擎处理）
        None
    }
}

/// 剥离 Python docstring 的字符串引号标记
///
/// 处理 `"""text"""`、`'''text'''`、`"text"`、`'text'`，
/// 以及前缀 `r`/`u`/`b`/`f`（含大小写组合）。
fn clean_python_docstring(raw: &str) -> String {
    let mut s = raw.trim();

    // 剥离字符串前缀 r/u/b/f/R/U/B/F 的任意组合
    while let Some(rest) = s.strip_prefix(|c: char| matches!(c, 'r' | 'u' | 'b' | 'f' | 'R' | 'U' | 'B' | 'F')) {
        s = rest;
    }

    // 三引号
    if let Some(inner) = s.strip_prefix("\"\"\"").and_then(|rest| rest.strip_suffix("\"\"\"")) {
        return clean_docstring_body(inner);
    }
    if let Some(inner) = s.strip_prefix("'''").and_then(|rest| rest.strip_suffix("'''")) {
        return clean_docstring_body(inner);
    }
    // 单引号
    if let Some(inner) = s.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        return inner.trim().to_string();
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')) {
        return inner.trim().to_string();
    }

    s.trim().to_string()
}

/// 清理多行 docstring 内部的缩进（PEP 257 约定）
fn clean_docstring_body(inner: &str) -> String {
    let lines: Vec<&str> = inner.lines().collect();
    if lines.is_empty() {
        return String::new();
    }

    // 第一行通常无前导空白（紧贴引号）
    let first = lines[0].trim_start();

    // 后续行：剥离共同前导空白
    let common_indent = lines
        .iter()
        .skip(1)
        .filter_map(|line| {
            if line.trim().is_empty() {
                None
            } else {
                Some(line.len() - line.trim_start().len())
            }
        })
        .min()
        .unwrap_or(0);

    let mut result = vec![first.to_string()];
    for line in lines.iter().skip(1) {
        // R11-DEEP-012: 使用 get() 而非直接索引，避免 common_indent 落在
        // 多字节 UTF-8 字符中间导致 panic。虽然 Python 源码缩进通常为 ASCII
        // 空格/Tab，但 docstring 内容可能包含 Unicode 空白（如 U+00A0），
        // 此时 common_indent（字节长度）可能不在字符边界上。
        if let Some(rest) = line.get(common_indent..) {
            result.push(rest.to_string());
        } else {
            result.push(String::new());
        }
    }

    result.join("\n").trim().to_string()
}

