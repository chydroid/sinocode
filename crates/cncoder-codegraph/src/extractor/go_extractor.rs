//! Go 语言提取器
//!
//! 对应 codegraph 的 src/extraction/languages/go.ts
//!
//! 配置 tree-sitter-go 语法树的节点类型映射和 Go 特有的提取逻辑：
//! - type_spec 包装 struct/interface 声明（通过 resolveTypeAliasKind 分发）
//! - 方法 receiver type 提取（`func (s *Type) method()` → Type）
//! - 导出符号检测（首字母大写）
//! - 方法可在顶层声明（methodsAreTopLevel = true）

use regex::Regex;
use tree_sitter::Node as SyntaxNode;

use crate::types::*;
use super::trait_def::{ImportInfo, LanguageExtractor};
use super::helpers::{get_child_by_field, get_node_text, named_children_vec};

/// Go 语言提取器
pub struct GoExtractor;

impl GoExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GoExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageExtractor for GoExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_declaration"]
    }

    fn class_types(&self) -> &[&str] {
        &[] // Go 没有类
    }

    fn method_types(&self) -> &[&str] {
        &["method_declaration"]
    }

    fn interface_types(&self) -> &[&str] {
        // 通过 type_spec → resolveTypeAliasKind 处理
        &[]
    }

    fn struct_types(&self) -> &[&str] {
        // 通过 type_spec → resolveTypeAliasKind 处理
        &[]
    }

    fn enum_types(&self) -> &[&str] {
        &[]
    }

    fn type_alias_types(&self) -> &[&str] {
        // Go 的 type_spec 包装 struct/interface/类型别名
        &["type_spec"]
    }

    fn import_types(&self) -> &[&str] {
        &["import_declaration"]
    }

    fn call_types(&self) -> &[&str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &[&str] {
        &["var_declaration", "short_var_declaration", "const_declaration"]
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
        Some("result")
    }

    fn methods_are_top_level(&self) -> bool {
        true
    }

    fn get_signature(&self, node: SyntaxNode, source: &str) -> Option<String> {
        let params = get_child_by_field(node, "parameters")?;
        let mut sig = get_node_text(params, source).to_string();
        if let Some(result) = get_child_by_field(node, "result") {
            sig.push(' ');
            sig.push_str(get_node_text(result, source));
        }
        Some(sig)
    }

    fn resolve_type_alias_kind(&self, node: SyntaxNode, _source: &str) -> Option<NodeKind> {
        // Go type_spec: `type Foo struct { ... }` or `type Bar interface { ... }`
        let type_child = get_child_by_field(node, "type")?;
        match type_child.kind() {
            "struct_type" => Some(NodeKind::Struct),
            "interface_type" => Some(NodeKind::Interface),
            _ => None,
        }
    }

    fn is_exported(&self, node: SyntaxNode, source: &str) -> bool {
        // Go: 标识符首字母大写表示导出
        let name_node = match get_child_by_field(node, "name") {
            Some(n) => n,
            None => return false,
        };
        let text = get_node_text(name_node, source);
        if let Some(first) = text.chars().next() {
            return first.is_ascii_uppercase();
        }
        false
    }

    fn get_receiver_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // Go method_declaration: func (sl *scrapeLoop) run(...)
        let receiver = get_child_by_field(node, "receiver")?;
        let text = get_node_text(receiver, source);

        // 从 "(sl *Type)", "(sl Type)", "(*Type)", "(Type)" 等形式提取类型名
        // 也支持泛型 receiver: "(s *Stack[T])"
        let re = Regex::new(r"\(\s*(?:[A-Za-z_]\w*\s+)?\*?\s*([A-Za-z_]\w*)").ok()?;
        let caps = re.captures(text)?;
        let type_name = caps.get(1)?.as_str().to_string();
        if type_name.is_empty() {
            None
        } else {
            Some(type_name)
        }
    }

    fn get_return_type(&self, node: SyntaxNode, source: &str) -> Option<String> {
        // Go: result 字段包含返回类型
        let result = get_child_by_field(node, "result")?;
        let text = get_node_text(result, source).trim().to_string();
        if text.is_empty() {
            return None;
        }
        // 简化：取第一个标识符作为类型名
        let re = Regex::new(r"\*?([A-Za-z_]\w*)").ok()?;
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

        // Go import_declaration 可能包含单个或多个 import_spec
        // 单个: import "fmt"
        // 多个: import ( "fmt"; "os" )
        // 这里只提取第一个 import_spec 的路径
        let mut found_spec: Option<SyntaxNode> = None;
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                if child.kind() == "import_spec" {
                    found_spec = Some(child);
                    break;
                }
                if child.kind() == "import_spec_list" {
                    // 查找列表中的第一个 import_spec
                    let inner_count = child.named_child_count();
                    for j in 0..inner_count {
                        if let Some(spec) = child.named_child(j) {
                            if spec.kind() == "import_spec" {
                                found_spec = Some(spec);
                                break;
                            }
                        }
                    }
                    if found_spec.is_some() {
                        break;
                    }
                }
            }
        }

        let spec = found_spec?;
        // import_spec 包含 interpreted_string_literal（包路径）和可选的 package_identifier（别名）
        let path_node = named_children_vec(spec)
            .into_iter()
            .find(|c| c.kind() == "interpreted_string_literal")?;
        let path = get_node_text(path_node, source)
            .trim_matches(|c: char| c == '"' || c == '`')
            .to_string();
        if path.is_empty() {
            return None;
        }
        Some(ImportInfo {
            module_name: path,
            signature: import_text,
            handled_refs: false,
        })
    }
}
