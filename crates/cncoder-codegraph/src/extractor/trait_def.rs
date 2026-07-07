//! LanguageExtractor trait 定义
//!
//! 对应 codegraph 的 src/extraction/tree-sitter-types.ts

use tree_sitter::Node as SyntaxNode;
use crate::types::*;

use super::helpers::get_preceding_docstring;

/// 导入信息（由语言的 extractImport hook 返回）
#[derive(Debug, Clone)]
pub struct ImportInfo {
    /// 被导入的模块/包名
    pub module_name: String,
    /// 完整导入语句文本
    pub signature: String,
    /// 如果为 true，hook 已自行创建未解析引用
    pub handled_refs: bool,
}

/// 变量声明信息（由语言的 extractVariables hook 返回）
#[derive(Debug, Clone)]
pub struct VariableInfo {
    /// 变量名
    pub name: String,
    /// 节点类型：variable 或 constant
    pub kind: NodeKind,
    /// 可选的签名文本
    pub signature: Option<String>,
    /// 如果设置，此声明实际上是函数，应作为函数提取
    pub delegate_to_function: bool,
}

/// 语言特定的提取配置 trait
///
/// 对应 codegraph 的 `LanguageExtractor` 接口。
/// 每种支持的语言提供此 trait 的实现，配置 tree-sitter AST
/// 节点类型映射和语言特定的提取逻辑。
pub trait LanguageExtractor: Send + Sync {
    // ── 节点类型映射 ──

    /// 函数节点类型
    fn function_types(&self) -> &[&str];
    /// 类节点类型
    fn class_types(&self) -> &[&str];
    /// 方法节点类型
    fn method_types(&self) -> &[&str];
    /// 接口/协议/trait 节点类型
    fn interface_types(&self) -> &[&str];
    /// 结构体节点类型
    fn struct_types(&self) -> &[&str];
    /// 枚举节点类型
    fn enum_types(&self) -> &[&str];
    /// 枚举成员节点类型
    fn enum_member_types(&self) -> &[&str] { &[] }
    /// 类型别名节点类型
    fn type_alias_types(&self) -> &[&str];
    /// 导入节点类型
    fn import_types(&self) -> &[&str];
    /// 函数调用节点类型
    fn call_types(&self) -> &[&str];
    /// 变量声明节点类型
    fn variable_types(&self) -> &[&str];
    /// 类字段节点类型
    fn field_types(&self) -> &[&str] { &[] }
    /// 类属性节点类型
    fn property_types(&self) -> &[&str] { &[] }

    // ── 字段名映射 ──

    /// 标识符/名称字段名
    fn name_field(&self) -> &str;
    /// 函数体字段名
    fn body_field(&self) -> &str;
    /// 参数字段名
    fn params_field(&self) -> &str;
    /// 返回类型字段名
    fn return_field(&self) -> Option<&str> { None }

    // ── 行为配置 ──

    /// 方法是否可以是顶层的（Go: true）
    fn methods_are_top_level(&self) -> bool { false }
    /// 接口声明使用的 NodeKind（Rust: Trait）
    fn interface_kind(&self) -> NodeKind { NodeKind::Interface }

    // ── 提取 hooks ──

    /// 解析符号名称
    fn resolve_name(&self, _node: SyntaxNode, _source: &str) -> Option<String> { None }

    /// 提取文档字符串
    ///
    /// 默认实现使用前导注释（C/JS/Rust 等通用约定）。
    /// Python 等语言可重写此方法从函数体内提取 docstring。
    fn get_docstring(&self, node: SyntaxNode, source: &str) -> Option<String> {
        get_preceding_docstring(node, source)
    }

    /// 提取签名
    fn get_signature(&self, _node: SyntaxNode, _source: &str) -> Option<String> { None }

    /// 提取可见性
    fn get_visibility(&self, _node: SyntaxNode, _source: &str) -> Option<Visibility> { None }

    /// 是否导出
    fn is_exported(&self, _node: SyntaxNode, _source: &str) -> bool { false }

    /// 是否异步
    fn is_async(&self, _node: SyntaxNode) -> bool { false }

    /// 是否静态
    fn is_static(&self, _node: SyntaxNode, _source: &str) -> bool { false }

    /// 变量声明是否为常量
    fn is_const(&self, _node: SyntaxNode) -> bool { false }

    /// 提取方法接收者类型名（Go 的 receiver type）
    fn get_receiver_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> { None }

    /// 提取返回类型
    fn get_return_type(&self, _node: SyntaxNode, _source: &str) -> Option<String> { None }

    /// 从导入节点提取导入信息
    fn extract_import(&self, _node: SyntaxNode, _source: &str) -> Option<ImportInfo> { None }

    /// 从变量声明节点提取变量信息
    fn extract_variables(&self, _node: SyntaxNode, _source: &str) -> Vec<VariableInfo> { Vec::new() }

    /// 解析类型别名节点的实际类型
    fn resolve_type_alias_kind(&self, _node: SyntaxNode, _source: &str) -> Option<NodeKind> { None }
}
