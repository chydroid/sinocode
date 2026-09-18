//! TreeSitterExtractor 核心提取引擎
//!
//! 对应 codegraph 的 src/extraction/tree-sitter.ts
//!
//! 使用 tree-sitter 解析源代码 AST，递归遍历语法树，
//! 通过 [`LanguageExtractor`] trait 的类型映射分发到对应的提取函数，
//! 生成节点（Node）、边（Edge）和未解析引用（UnresolvedReference）。

use std::time::Instant;

use tree_sitter::{Node as SyntaxNode, Parser, Tree};

use crate::types::*;

use super::trait_def::LanguageExtractor;
use super::helpers::{get_child_by_field, get_node_text};
use super::{detect_language, get_extractor};

/// 节点创建时的可选附加属性
#[derive(Default)]
struct NodeExtra {
    docstring: Option<String>,
    signature: Option<String>,
    visibility: Option<Visibility>,
    is_exported: bool,
    is_async: bool,
    is_static: bool,
    return_type: Option<String>,
    qualified_name_override: Option<String>,
}

/// Tree-sitter 提取器
///
/// 持有提取过程中的可变状态（nodes、edges、references、scope stack），
/// 通过 `extract()` 方法执行完整提取并返回结果。
pub struct TreeSitterExtractor<'a> {
    extractor: &'a dyn LanguageExtractor,
    language: Language,
    file_path: String,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    unresolved_references: Vec<UnresolvedReference>,
    errors: Vec<ExtractionError>,
    node_stack: Vec<String>,
}

impl<'a> TreeSitterExtractor<'a> {
    /// 创建新的提取器实例
    pub fn new(
        extractor: &'a dyn LanguageExtractor,
        language: Language,
        file_path: String,
    ) -> Self {
        Self {
            extractor,
            language,
            file_path,
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: Vec::new(),
            node_stack: Vec::new(),
        }
    }

    /// 执行提取
    ///
    /// 解析源代码 → 创建文件节点 → 递归遍历 AST → 返回结果
    pub fn extract(mut self, source: &str) -> ExtractionResult {
        let start = Instant::now();

        let parser_language = match get_parser_language(self.language) {
            Some(lang) => lang,
            None => {
                return ExtractionResult {
                    nodes: Vec::new(),
                    edges: Vec::new(),
                    unresolved_references: Vec::new(),
                    errors: vec![ExtractionError {
                        message: format!("Unsupported language: {}", self.language.as_str()),
                        file_path: Some(self.file_path.clone()),
                        line: None,
                        column: None,
                        severity: ErrorSeverity::Error,
                        code: Some("unsupported_language".to_string()),
                    }],
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        let mut parser = Parser::new();
        if let Err(e) = parser.set_language(&parser_language) {
            return ExtractionResult {
                nodes: Vec::new(),
                edges: Vec::new(),
                unresolved_references: Vec::new(),
                errors: vec![ExtractionError {
                    message: format!("Failed to set parser language: {}", e),
                    file_path: Some(self.file_path.clone()),
                    line: None,
                    column: None,
                    severity: ErrorSeverity::Error,
                    code: Some("parser_error".to_string()),
                }],
                duration_ms: start.elapsed().as_millis() as u64,
            };
        }

        let tree: Tree = match parser.parse(source, None) {
            Some(t) => t,
            None => {
                return ExtractionResult {
                    nodes: Vec::new(),
                    edges: Vec::new(),
                    unresolved_references: Vec::new(),
                    errors: vec![ExtractionError {
                        message: "Parser returned null tree".to_string(),
                        file_path: Some(self.file_path.clone()),
                        line: None,
                        column: None,
                        severity: ErrorSeverity::Error,
                        code: Some("parse_error".to_string()),
                    }],
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        };

        let root = tree.root_node();

        // 创建文件节点
        let file_id = format!("file:{}", self.file_path);
        let line_count = source.lines().count().max(1) as u32;
        let file_node = Node {
            id: file_id.clone(),
            kind: NodeKind::File,
            name: self
                .file_path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&self.file_path)
                .to_string(),
            qualified_name: self.file_path.clone(),
            file_path: self.file_path.clone(),
            language: self.language,
            start_line: 1,
            end_line: line_count,
            start_column: 0,
            end_column: 0,
            updated_at: chrono::Utc::now().timestamp_millis(),
            ..Default::default()
        };
        self.nodes.push(file_node);
        self.node_stack.push(file_id);

        // 递归遍历 AST
        self.visit_node(root, source);

        // 弹出文件节点
        self.node_stack.pop();

        ExtractionResult {
            nodes: self.nodes,
            edges: self.edges,
            unresolved_references: self.unresolved_references,
            errors: self.errors,
            duration_ms: start.elapsed().as_millis() as u64,
        }
    }

    /// 递归访问 AST 节点，根据节点类型分发到对应的提取函数
    fn visit_node(&mut self, node: SyntaxNode, source: &str) {
        let node_type = node.kind();

        // 函数声明
        if self.type_list_contains(self.extractor.function_types(), node_type) {
            if self.is_inside_class_like()
                && self.type_list_contains(self.extractor.method_types(), node_type)
            {
                self.extract_method(node, source);
            } else {
                self.extract_function(node, source);
            }
            return;
        }

        // 类声明
        if self.type_list_contains(self.extractor.class_types(), node_type) {
            self.extract_class(node, source, NodeKind::Class);
            return;
        }

        // 方法声明（未被 functionTypes 处理的）
        if self.type_list_contains(self.extractor.method_types(), node_type) {
            self.extract_method(node, source);
            return;
        }

        // 接口/协议/trait 声明
        if self.type_list_contains(self.extractor.interface_types(), node_type) {
            self.extract_interface(node, source);
            return;
        }

        // 结构体声明
        if self.type_list_contains(self.extractor.struct_types(), node_type) {
            self.extract_struct(node, source);
            return;
        }

        // 枚举声明
        if self.type_list_contains(self.extractor.enum_types(), node_type) {
            self.extract_enum(node, source);
            return;
        }

        // 类型别名
        if self.type_list_contains(self.extractor.type_alias_types(), node_type) {
            self.extract_type_alias(node, source);
            return;
        }

        // 枚举成员
        if self.type_list_contains(self.extractor.enum_member_types(), node_type)
            && self.is_inside_class_like()
        {
            self.extract_enum_member(node, source);
            return;
        }

        // 类属性
        if !self.extractor.property_types().is_empty()
            && self.type_list_contains(self.extractor.property_types(), node_type)
            && self.is_inside_class_like()
        {
            self.extract_property(node, source);
            return;
        }

        // 类字段
        if !self.extractor.field_types().is_empty()
            && self.type_list_contains(self.extractor.field_types(), node_type)
            && self.is_inside_class_like()
        {
            self.extract_field(node, source);
            return;
        }

        // 变量声明（仅顶层，不含类内部局部变量）
        if self.type_list_contains(self.extractor.variable_types(), node_type)
            && !self.is_inside_class_like()
        {
            self.extract_variable(node, source);
            return;
        }

        // 导入语句
        if self.type_list_contains(self.extractor.import_types(), node_type) {
            self.extract_import(node, source);
            return;
        }

        // 函数调用
        if self.type_list_contains(self.extractor.call_types(), node_type) {
            self.extract_call(node, source);
        }

        // 递归访问所有命名子节点
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                self.visit_node(child, source);
            }
        }
    }

    /// 创建节点并添加到结果中，同时建立从父节点的 contains 边
    fn create_node(
        &mut self,
        kind: NodeKind,
        name: &str,
        node: SyntaxNode,
        _source: &str,
        extra: NodeExtra,
    ) -> Option<String> {
        if name.is_empty() || name == "<anonymous>" {
            return None;
        }

        let qualified_name = extra
            .qualified_name_override
            .clone()
            .unwrap_or_else(|| self.build_qualified_name(name));

        let id = generate_node_id(&self.file_path, &qualified_name);

        let new_node = Node {
            id: id.clone(),
            kind,
            name: name.to_string(),
            qualified_name,
            file_path: self.file_path.clone(),
            language: self.language,
            start_line: (node.start_position().row + 1) as u32,
            end_line: (node.end_position().row + 1) as u32,
            start_column: node.start_position().column as u32,
            end_column: node.end_position().column as u32,
            docstring: extra.docstring,
            signature: extra.signature,
            visibility: extra.visibility,
            is_exported: extra.is_exported,
            is_async: extra.is_async,
            is_static: extra.is_static,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: extra.return_type,
            updated_at: chrono::Utc::now().timestamp_millis(),
        };

        self.nodes.push(new_node);

        // 建立 contains 边
        if let Some(parent_id) = self.node_stack.last().cloned() {
            self.edges.push(Edge {
                source: parent_id,
                target: id.clone(),
                kind: EdgeKind::Contains,
                metadata: None,
                line: None,
                column: None,
                provenance: Some(EdgeProvenance::TreeSitter),
            });
        }

        Some(id)
    }

    /// 从 scope stack 构建限定名（parent::child::...::name）
    fn build_qualified_name(&self, name: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        for node_id in &self.node_stack {
            if let Some(node) = self.nodes.iter().find(|n| &n.id == node_id) {
                if node.kind != NodeKind::File {
                    parts.push(node.name.clone());
                }
            }
        }
        parts.push(name.to_string());
        parts.join("::")
    }

    /// 提取符号名称
    ///
    /// 优先级：resolveName hook → name 字段 → 第一个标识符子节点 → "<anonymous>"
    fn extract_name(&self, node: SyntaxNode, source: &str) -> String {
        if let Some(name) = self.extractor.resolve_name(node, source) {
            return name;
        }

        if let Some(name_node) = get_child_by_field(node, self.extractor.name_field()) {
            let text = get_node_text(name_node, source).to_string();
            if !text.is_empty() {
                return text;
            }
        }

        // 回退到第一个标识符类型子节点
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                match child.kind() {
                    "identifier"
                    | "type_identifier"
                    | "simple_identifier"
                    | "constant"
                    | "field_identifier" => {
                        return get_node_text(child, source).to_string();
                    }
                    _ => {}
                }
            }
        }

        "<anonymous>".to_string()
    }

    /// 判断当前 scope stack 顶部是否为类容器
    fn is_inside_class_like(&self) -> bool {
        let parent_id = match self.node_stack.last() {
            Some(id) => id,
            None => return false,
        };
        let parent = match self.nodes.iter().find(|n| &n.id == parent_id) {
            Some(n) => n,
            None => return false,
        };
        matches!(
            parent.kind,
            NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Protocol
                | NodeKind::Enum
                | NodeKind::Module
        )
    }

    /// 提取函数声明
    fn extract_function(&mut self, node: SyntaxNode, source: &str) {
        // 如果有 receiver type，作为方法提取
        if let Some(receiver) = self.extractor.get_receiver_type(node, source) {
            self.extract_method_with_receiver(node, source, &receiver);
            return;
        }

        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            // 匿名函数仍需遍历函数体
            if let Some(body) = get_child_by_field(node, self.extractor.body_field()) {
                self.visit_function_body(body, source);
            }
            return;
        }

        let docstring = self.extractor.get_docstring(node, source);
        let signature = self.extractor.get_signature(node, source);
        let visibility = self.extractor.get_visibility(node, source);
        let is_exported = self.extractor.is_exported(node, source);
        let is_async = self.extractor.is_async(node);
        let is_static = self.extractor.is_static(node, source);
        let return_type = self.extractor.get_return_type(node, source);

        let extra = NodeExtra {
            docstring,
            signature,
            visibility,
            is_exported,
            is_async,
            is_static,
            return_type,
            qualified_name_override: None,
        };

        let func_id = self.create_node(NodeKind::Function, &name, node, source, extra);
        if func_id.is_none() {
            return;
        }

        // 提取继承关系（函数无继承，但子节点可能有结构声明）
        // 压入 scope 并遍历函数体
        self.node_stack.push(func_id.unwrap());
        if let Some(body) = get_child_by_field(node, self.extractor.body_field()) {
            self.visit_function_body(body, source);
        }
        self.node_stack.pop();
    }

    /// 提取方法声明
    fn extract_method(&mut self, node: SyntaxNode, source: &str) {
        // 如果不在类内且无 receiver type，退化为函数提取
        if !self.is_inside_class_like()
            && !self.extractor.methods_are_top_level()
            && self.extractor.get_receiver_type(node, source).is_none()
        {
            self.extract_function(node, source);
            return;
        }

        let receiver = self.extractor.get_receiver_type(node, source);
        self.extract_method_with_receiver(node, source, &receiver.unwrap_or_default());
    }

    /// 提取方法（带 receiver type）
    fn extract_method_with_receiver(
        &mut self,
        node: SyntaxNode,
        source: &str,
        receiver_type: &str,
    ) {
        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            if let Some(body) = get_child_by_field(node, self.extractor.body_field()) {
                self.visit_function_body(body, source);
            }
            return;
        }

        let docstring = self.extractor.get_docstring(node, source);
        let signature = self.extractor.get_signature(node, source);
        let visibility = self.extractor.get_visibility(node, source);
        let is_async = self.extractor.is_async(node);
        let is_static = self.extractor.is_static(node, source);
        let return_type = self.extractor.get_return_type(node, source);

        // receiver type 形成限定名前缀（Rust: Type::method, Go: Type::method）
        let qualified_name_override = if !receiver_type.is_empty()
            && (self.extractor.methods_are_top_level() || !self.is_inside_class_like())
        {
            Some(format!("{}::{}", receiver_type, name))
        } else {
            None
        };

        let extra = NodeExtra {
            docstring,
            signature,
            visibility,
            is_exported: false,
            is_async,
            is_static,
            return_type,
            qualified_name_override,
        };

        let method_id = self.create_node(NodeKind::Method, &name, node, source, extra);
        if method_id.is_none() {
            return;
        }
        let method_id = method_id.unwrap();

        // 如果有 receiver type 但不在类内，为所属 struct/trait 添加 contains 边
        if !receiver_type.is_empty() && !self.is_inside_class_like() {
            let owner = self.nodes.iter().find(|n| {
                n.name == receiver_type
                    && n.file_path == self.file_path
                    && matches!(
                        n.kind,
                        NodeKind::Struct
                            | NodeKind::Class
                            | NodeKind::Enum
                            | NodeKind::Trait
                            | NodeKind::Interface
                    )
            });
            if let Some(owner) = owner {
                self.edges.push(Edge {
                    source: owner.id.clone(),
                    target: method_id.clone(),
                    kind: EdgeKind::Contains,
                    metadata: None,
                    line: None,
                    column: None,
                    provenance: Some(EdgeProvenance::TreeSitter),
                });
            }
        }

        // 压入 scope 并遍历函数体
        self.node_stack.push(method_id);
        if let Some(body) = get_child_by_field(node, self.extractor.body_field()) {
            self.visit_function_body(body, source);
        }
        self.node_stack.pop();
    }

    /// 提取类声明
    fn extract_class(&mut self, node: SyntaxNode, source: &str, kind: NodeKind) {
        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            return;
        }

        let docstring = self.extractor.get_docstring(node, source);
        let visibility = self.extractor.get_visibility(node, source);
        let is_exported = self.extractor.is_exported(node, source);

        let extra = NodeExtra {
            docstring,
            signature: None,
            visibility,
            is_exported,
            is_async: false,
            is_static: false,
            return_type: None,
            qualified_name_override: None,
        };

        let class_id = self.create_node(kind, &name, node, source, extra);
        if class_id.is_none() {
            return;
        }
        let class_id = class_id.unwrap();

        // 提取继承关系
        self.extract_inheritance(node, source, &class_id);

        // 压入 scope 并遍历类体
        self.node_stack.push(class_id);
        let body = get_child_by_field(node, self.extractor.body_field()).unwrap_or(node);
        let count = body.named_child_count();
        for i in 0..count {
            if let Some(child) = body.named_child(i) {
                self.visit_node(child, source);
            }
        }
        self.node_stack.pop();
    }

    /// 提取接口/协议/trait 声明
    fn extract_interface(&mut self, node: SyntaxNode, source: &str) {
        let kind = self.extractor.interface_kind();
        self.extract_class(node, source, kind);
    }

    /// 提取结构体声明
    fn extract_struct(&mut self, node: SyntaxNode, source: &str) {
        self.extract_class(node, source, NodeKind::Struct);
    }

    /// 提取枚举声明
    fn extract_enum(&mut self, node: SyntaxNode, source: &str) {
        self.extract_class(node, source, NodeKind::Enum);
    }

    /// 提取类型别名
    fn extract_type_alias(&mut self, node: SyntaxNode, source: &str) {
        // 检查语言是否提供了 resolveTypeAliasKind hook
        let kind = self
            .extractor
            .resolve_type_alias_kind(node, source)
            .unwrap_or(NodeKind::TypeAlias);

        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            return;
        }

        let docstring = self.extractor.get_docstring(node, source);
        let is_exported = self.extractor.is_exported(node, source);

        let extra = NodeExtra {
            docstring,
            signature: None,
            visibility: None,
            is_exported,
            is_async: false,
            is_static: false,
            return_type: None,
            qualified_name_override: None,
        };

        let type_id = self.create_node(kind, &name, node, source, extra);
        if type_id.is_none() {
            return;
        }
        let type_id = type_id.unwrap();

        // 遍历类型别名内部（如 Go 的 type Foo struct {}）
        self.node_stack.push(type_id);
        let body = get_child_by_field(node, self.extractor.body_field()).unwrap_or(node);
        let count = body.named_child_count();
        for i in 0..count {
            if let Some(child) = body.named_child(i) {
                self.visit_node(child, source);
            }
        }
        self.node_stack.pop();
    }

    /// 提取枚举成员
    fn extract_enum_member(&mut self, node: SyntaxNode, source: &str) {
        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            return;
        }

        let extra = NodeExtra {
            qualified_name_override: None,
            ..Default::default()
        };

        self.create_node(NodeKind::EnumMember, &name, node, source, extra);
    }

    /// 提取类属性
    fn extract_property(&mut self, node: SyntaxNode, source: &str) {
        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            return;
        }

        let visibility = self.extractor.get_visibility(node, source);
        let is_static = self.extractor.is_static(node, source);

        let extra = NodeExtra {
            visibility,
            is_static,
            ..Default::default()
        };

        self.create_node(NodeKind::Property, &name, node, source, extra);
    }

    /// 提取类字段
    fn extract_field(&mut self, node: SyntaxNode, source: &str) {
        let name = self.extract_name(node, source);
        if name == "<anonymous>" {
            return;
        }

        let visibility = self.extractor.get_visibility(node, source);
        let is_static = self.extractor.is_static(node, source);

        let extra = NodeExtra {
            visibility,
            is_static,
            ..Default::default()
        };

        self.create_node(NodeKind::Field, &name, node, source, extra);
    }

    /// 提取变量声明
    fn extract_variable(&mut self, node: SyntaxNode, source: &str) {
        let variables = self.extractor.extract_variables(node, source);
        if variables.is_empty() {
            // 无 extractVariables hook，尝试通用提取
            let name = self.extract_name(node, source);
            if name == "<anonymous>" {
                return;
            }
            let is_const = self.extractor.is_const(node);
            let kind = if is_const {
                NodeKind::Constant
            } else {
                NodeKind::Variable
            };
            let signature = self.extractor.get_signature(node, source);
            let extra = NodeExtra {
                signature,
                ..Default::default()
            };
            self.create_node(kind, &name, node, source, extra);
            return;
        }

        // 使用语言提供的变量信息
        for var in variables {
            if var.delegate_to_function {
                // 变量实际是函数（如 const fn = () => {}），作为函数提取
                let extra = NodeExtra {
                    signature: var.signature,
                    ..Default::default()
                };
                self.create_node(NodeKind::Function, &var.name, node, source, extra);
            } else {
                let extra = NodeExtra {
                    signature: var.signature,
                    ..Default::default()
                };
                self.create_node(var.kind, &var.name, node, source, extra);
            }
        }
    }

    /// 提取导入语句
    fn extract_import(&mut self, node: SyntaxNode, source: &str) {
        let import_text = get_node_text(node, source).trim().to_string();

        if let Some(info) = self.extractor.extract_import(node, source) {
            // 创建 import 节点
            let extra = NodeExtra {
                signature: Some(info.signature.clone()),
                ..Default::default()
            };
            let import_id = self.create_node(NodeKind::Import, &info.module_name, node, source, extra);

            // 创建未解析引用（除非 hook 已处理）
            if !info.handled_refs {
                if let Some(parent_id) = self.node_stack.last().cloned() {
                    self.unresolved_references.push(UnresolvedReference {
                        from_node_id: parent_id,
                        reference_name: info.module_name.clone(),
                        reference_kind: "imports".to_string(),
                        line: (node.start_position().row + 1) as u32,
                        column: node.start_position().column as u32,
                        candidates: Vec::new(),
                        file_path: self.file_path.clone(),
                        language: self.language,
                    });
                }
            }
            let _ = import_id;
            return;
        }

        // 通用回退：使用节点文本作为模块名
        let module_name = get_node_text(node, source).trim().to_string();
        if module_name.is_empty() {
            return;
        }

        let extra = NodeExtra {
            signature: Some(import_text),
            ..Default::default()
        };
        self.create_node(NodeKind::Import, &module_name, node, source, extra);
    }

    /// 提取函数调用 → 未解析引用
    fn extract_call(&mut self, node: SyntaxNode, source: &str) {
        let caller_id = match self.node_stack.last().cloned() {
            Some(id) => id,
            None => return,
        };

        let callee_name = self.extract_callee_name(node, source);
        if callee_name.is_empty() {
            return;
        }

        self.unresolved_references.push(UnresolvedReference {
            from_node_id: caller_id,
            reference_name: callee_name,
            reference_kind: "calls".to_string(),
            line: (node.start_position().row + 1) as u32,
            column: node.start_position().column as u32,
            candidates: Vec::new(),
            file_path: self.file_path.clone(),
            language: self.language,
        });
    }

    /// 从调用表达式提取被调用者名称
    ///
    /// 支持常见模式：
    /// - `foo()` → "foo"
    /// - `obj.method()` → "obj.method"
    /// - `Type::method()` → "Type::method"
    /// - `a.b.c()` → "a.b.c"
    fn extract_callee_name(&self, node: SyntaxNode, source: &str) -> String {
        // call_expression 通常有 function 字段指向被调用者
        let callee = get_child_by_field(node, "function")
            .or_else(|| get_child_by_field(node, "callee"))
            .or_else(|| node.named_child(0));

        let callee = match callee {
            Some(c) => c,
            None => return String::new(),
        };

        match callee.kind() {
            "identifier" | "simple_identifier" | "type_identifier" => {
                get_node_text(callee, source).to_string()
            }
            "member_expression" | "field_access" | "scoped_identifier"
            | "scoped_type_identifier" => {
                // 提取完整路径：a.b.c 或 a::b::c
                get_node_text(callee, source).to_string()
            }
            "call_expression" => {
                // 链式调用：foo().bar() — 只取最外层
                String::new()
            }
            _ => {
                // 回退到节点文本
                let text = get_node_text(callee, source).trim().to_string();
                if text.len() < 100 {
                    text
                } else {
                    String::new()
                }
            }
        }
    }

    /// 遍历函数体，提取调用和嵌套结构
    ///
    /// 与 `visit_node` 不同，此函数不提取变量声明（避免局部变量爆炸），
    /// 只关注函数调用和嵌套的类型声明。
    fn visit_function_body(&mut self, body: SyntaxNode, source: &str) {
        let node_type = body.kind();

        // 函数调用
        if self.type_list_contains(self.extractor.call_types(), node_type) {
            self.extract_call(body, source);
        }

        // 嵌套的命名函数声明 → 作为独立节点提取
        if self.type_list_contains(self.extractor.function_types(), node_type) {
            let name = self.extract_name(body, source);
            if name != "<anonymous>" {
                self.extract_function(body, source);
                return;
            }
        }

        // 嵌套的类/结构体/枚举声明
        if self.type_list_contains(self.extractor.class_types(), node_type) {
            self.extract_class(body, source, NodeKind::Class);
            return;
        }
        if self.type_list_contains(self.extractor.struct_types(), node_type) {
            self.extract_struct(body, source);
            return;
        }
        if self.type_list_contains(self.extractor.enum_types(), node_type) {
            self.extract_enum(body, source);
            return;
        }
        if self.type_list_contains(self.extractor.interface_types(), node_type) {
            self.extract_interface(body, source);
            return;
        }

        // 递归遍历子节点
        let count = body.named_child_count();
        for i in 0..count {
            if let Some(child) = body.named_child(i) {
                self.visit_function_body(child, source);
            }
        }
    }

    /// 提取继承关系（extends/implements）
    ///
    /// 通用提取：扫描类节点的子节点，寻找类型标识符作为父类/接口引用。
    fn extract_inheritance(&mut self, node: SyntaxNode, source: &str, class_id: &str) {
        // 尝试常见的字段名：superclass, interfaces, protocols, traits
        for field_name in &["superclass", "interfaces", "protocols", "traits", "implements"] {
            if let Some(parent_node) = get_child_by_field(node, field_name) {
                self.collect_type_references(parent_node, source, class_id, "extends");
            }
        }

        // Rust: impl Trait for Type — 处理 impl 块
        if node.kind() == "impl_item" {
            // Rust impl 块: impl Trait for Type { ... }
            // Trait 是第一个类型参数，Type 是 for 后面的类型
            let mut found_for = false;
            let count = node.named_child_count();
            for i in 0..count {
                if let Some(child) = node.named_child(i) {
                    match child.kind() {
                        "for" => found_for = true,
                        "type_identifier" | "generic_type" | "scoped_type_identifier" => {
                            let type_name = self.normalize_type_name(child, source);
                            if !type_name.is_empty() {
                                let kind = if found_for { "implements" } else { "extends" };
                                self.unresolved_references.push(UnresolvedReference {
                                    from_node_id: class_id.to_string(),
                                    reference_name: type_name,
                                    reference_kind: kind.to_string(),
                                    line: (child.start_position().row + 1) as u32,
                                    column: child.start_position().column as u32,
                                    candidates: Vec::new(),
                                    file_path: self.file_path.clone(),
                                    language: self.language,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// 从类型节点收集类型引用
    fn collect_type_references(
        &mut self,
        node: SyntaxNode,
        source: &str,
        from_id: &str,
        kind: &str,
    ) {
        let node_type = node.kind();
        match node_type {
            "type_identifier" | "class_type" | "generic_type" | "scoped_type_identifier" => {
                let name = self.normalize_type_name(node, source);
                if !name.is_empty() {
                    self.unresolved_references.push(UnresolvedReference {
                        from_node_id: from_id.to_string(),
                        reference_name: name,
                        reference_kind: kind.to_string(),
                        line: (node.start_position().row + 1) as u32,
                        column: node.start_position().column as u32,
                        candidates: Vec::new(),
                        file_path: self.file_path.clone(),
                        language: self.language,
                    });
                }
            }
            // 递归子节点
            _ => {
                let count = node.named_child_count();
                for i in 0..count {
                    if let Some(child) = node.named_child(i) {
                        self.collect_type_references(child, source, from_id, kind);
                    }
                }
            }
        }
    }

    /// 规范化类型名称（去除泛型参数、引用符号等）
    fn normalize_type_name(&self, node: SyntaxNode, source: &str) -> String {
        let text = get_node_text(node, source).trim().to_string();
        // 去除泛型参数: Foo<Bar> → Foo
        let text = if let Some(idx) = text.find('<') {
            text[..idx].trim().to_string()
        } else {
            text
        };
        // 去除引用符号: &Foo → Foo
        let text = text.trim_start_matches('&').trim().to_string();
        // 取最后一段限定名: a::b::Foo → Foo
        let text = text
            .rsplit("::")
            .next()
            .unwrap_or(&text)
            .trim()
            .to_string();
        // 只保留合法标识符
        if text
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
        {
            text
        } else {
            String::new()
        }
    }

    /// 辅助：检查类型列表是否包含某节点类型
    fn type_list_contains(&self, list: &[&str], node_type: &str) -> bool {
        list.contains(&node_type)
    }
}

/// 获取 tree-sitter 解析器语言
fn get_parser_language(language: Language) -> Option<tree_sitter::Language> {
    match language {
        Language::Rust => Some(tree_sitter_rust::language()),
        Language::Python => Some(tree_sitter_python::language()),
        Language::JavaScript | Language::Jsx => Some(tree_sitter_javascript::language()),
        Language::TypeScript => Some(tree_sitter_typescript::language_typescript()),
        Language::Tsx => Some(tree_sitter_typescript::language_tsx()),
        Language::Go => Some(tree_sitter_go::language()),
        Language::Java => Some(tree_sitter_java::language()),
        Language::C => Some(tree_sitter_c::language()),
        Language::Cpp => Some(tree_sitter_cpp::language()),
        Language::Php => Some(tree_sitter_php::language_php()),
        Language::Html => unsafe {
            let raw = tree_sitter_html::LANGUAGE.into_raw();
            Some(tree_sitter::Language::from_raw(
                raw() as *const tree_sitter::ffi::TSLanguage
            ))
        },
        Language::CSharp => unsafe {
            let raw = tree_sitter_c_sharp::LANGUAGE.into_raw();
            Some(tree_sitter::Language::from_raw(
                raw() as *const tree_sitter::ffi::TSLanguage
            ))
        },
        Language::Ruby => unsafe {
            let raw = tree_sitter_ruby::LANGUAGE.into_raw();
            Some(tree_sitter::Language::from_raw(
                raw() as *const tree_sitter::ffi::TSLanguage
            ))
        },
        Language::Swift => Some(tree_sitter_swift::language()),
        Language::Kotlin => Some(tree_sitter_kotlin::language()),
        Language::Dart => Some(tree_sitter_dart::language()),
        Language::Lua => Some(tree_sitter_lua::language()),
        // ArkTS 复用 TypeScript 语法（ArkTS 是 TS 超集）
        Language::ArkTs => Some(tree_sitter_typescript::language_typescript()),
        // R：现代 tree-sitter 语法，通过 `LANGUAGE.into_raw()` 桥接核心 0.22
        Language::R => unsafe {
            let raw = tree_sitter_r::LANGUAGE.into_raw();
            Some(tree_sitter::Language::from_raw(
                raw() as *const tree_sitter::ffi::TSLanguage
            ))
        },
        Language::Scala => Some(tree_sitter_scala::language()),
        Language::Bash => Some(tree_sitter_bash::language()),
        Language::Haskell => Some(tree_sitter_haskell::language()),
        // 暂无可用语法（sql/objc/zig/perl 的 crates.io 语法与核心 tree-sitter 0.22 冲突）
        Language::Unknown
        | Language::ObjectiveC
        | Language::Sql
        | Language::Perl
        | Language::Zig => None,
    }
}

/// 提取引擎：高层门面，自动检测语言并分发到对应提取器
///
/// 对应 codegraph 的 TreeSitterExtractor 类的外部接口
pub struct ExtractionEngine;

impl ExtractionEngine {
    /// 创建新引擎
    pub fn new() -> Self {
        Self
    }

    /// 从文件路径自动检测语言并提取
    pub fn extract_file(&self, file_path: &str, source: &str) -> ExtractionResult {
        let language = detect_language(file_path);
        self.extract_with_language(language, file_path, source)
    }

    /// 使用指定语言提取
    pub fn extract_with_language(
        &self,
        language: Language,
        file_path: &str,
        source: &str,
    ) -> ExtractionResult {
        if language == Language::Unknown {
            return ExtractionResult {
                errors: vec![ExtractionError {
                    message: format!("Unsupported language for file: {}", file_path),
                    file_path: Some(file_path.to_string()),
                    line: None,
                    column: None,
                    severity: ErrorSeverity::Error,
                    code: Some("unsupported_language".to_string()),
                }],
                ..Default::default()
            };
        }

        let extractor = match get_extractor(language) {
            Some(e) => e,
            None => {
                return ExtractionResult {
                    errors: vec![ExtractionError {
                        message: format!(
                            "No extractor registered for language: {}",
                            language.as_str()
                        ),
                        file_path: Some(file_path.to_string()),
                        line: None,
                        column: None,
                        severity: ErrorSeverity::Error,
                        code: Some("no_extractor".to_string()),
                    }],
                    ..Default::default()
                };
            }
        };

        let ts_extractor = TreeSitterExtractor::new(&*extractor, language, file_path.to_string());
        ts_extractor.extract(source)
    }
}

impl Default for ExtractionEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_rust_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
"#;
        let result = engine.extract_file("test.rs", source);

        assert!(result.errors.is_empty(), "Should have no errors: {:?}", result.errors);
        // 至少有 file 节点和 function 节点
        assert!(result.nodes.len() >= 2, "Should have at least 2 nodes: {:?}", result.nodes);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("Should have a function node");
        assert_eq!(func.name, "add");
        assert!(func.is_exported, "pub fn should be exported");
        assert_eq!(func.signature, Some("(a: i32, b: i32) -> i32".to_string()));
        // i32 是 primitive_type，原 codegraph 对基本类型返回 None（避免创建无效引用）
        assert_eq!(func.return_type, None);
    }

    #[test]
    fn test_extract_rust_struct() {
        let engine = ExtractionEngine::new();
        let source = r#"
pub struct Point {
    pub x: f64,
    pub y: f64,
}
"#;
        let result = engine.extract_file("test.rs", source);

        let struct_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct)
            .expect("Should have a struct node");
        assert_eq!(struct_node.name, "Point");

        // 字段应被提取为 field 节点
        let fields: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Field)
            .collect();
        assert_eq!(fields.len(), 2, "Should have 2 fields: {:?}", fields);

        let field_names: Vec<_> = fields.iter().map(|f| f.name.as_str()).collect();
        assert!(field_names.contains(&"x"));
        assert!(field_names.contains(&"y"));
    }

    #[test]
    fn test_extract_rust_impl_method() {
        let engine = ExtractionEngine::new();
        let source = r#"
pub struct Counter {
    value: i32,
}

impl Counter {
    pub fn new() -> Self {
        Self { value: 0 }
    }

    pub fn increment(&mut self) {
        self.value += 1;
    }
}
"#;
        let result = engine.extract_file("test.rs", source);

        // Counter struct
        let struct_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct)
            .expect("Should have a struct node");
        assert_eq!(struct_node.name, "Counter");

        // new() and increment() methods
        let methods: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .collect();
        assert_eq!(methods.len(), 2, "Should have 2 methods: {:?}", methods);

        let method_names: Vec<_> = methods.iter().map(|m| m.name.as_str()).collect();
        assert!(method_names.contains(&"new"));
        assert!(method_names.contains(&"increment"));

        // 方法应有 receiver type，限定名为 Counter::new / Counter::increment
        let new_method = methods.iter().find(|m| m.name == "new").unwrap();
        assert_eq!(new_method.qualified_name, "Counter::new");
    }

    #[test]
    fn test_extract_rust_trait() {
        let engine = ExtractionEngine::new();
        let source = r#"
pub trait Drawable {
    fn draw(&self);
    fn area(&self) -> f64;
}
"#;
        let result = engine.extract_file("test.rs", source);

        let trait_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Trait)
            .expect("Should have a trait node");
        assert_eq!(trait_node.name, "Drawable");

        // Trait 方法
        let methods: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .collect();
        assert_eq!(methods.len(), 2, "Should have 2 trait methods: {:?}", methods);
    }

    #[test]
    fn test_extract_rust_use_declaration() {
        let engine = ExtractionEngine::new();
        let source = r#"
use std::collections::HashMap;
use serde::{Serialize, Deserialize};
"#;
        let result = engine.extract_file("test.rs", source);

        let imports: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .collect();
        assert!(
            !imports.is_empty(),
            "Should have at least 1 import: {:?}",
            imports
        );

        // use std::collections::HashMap → module_name 应为 "std"
        let std_import = imports.iter().find(|i| i.name == "std");
        assert!(std_import.is_some(), "Should have std import: {:?}", imports);

        // 应有 imports 类型的未解析引用
        let import_refs: Vec<_> = result
            .unresolved_references
            .iter()
            .filter(|r| r.reference_kind == "imports")
            .collect();
        assert!(!import_refs.is_empty(), "Should have import references");
    }

    #[test]
    fn test_extract_python_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
def greet(name):
    """Greet someone."""
    print(f"Hello, {name}!")
"#;
        let result = engine.extract_file("test.py", source);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("Should have a function node");
        assert_eq!(func.name, "greet");
        assert!(func.docstring.is_some(), "Should have docstring");
        assert!(func.docstring.as_ref().unwrap().contains("Greet someone"));
    }

    #[test]
    fn test_extract_python_class() {
        let engine = ExtractionEngine::new();
        let source = r#"
class Animal:
    """Base animal class."""

    def __init__(self, name):
        self.name = name

    def speak(self):
        pass
"#;
        let result = engine.extract_file("test.py", source);

        let class = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class)
            .expect("Should have a class node");
        assert_eq!(class.name, "Animal");

        // 类内方法应被提取为 method
        let methods: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .collect();
        assert_eq!(methods.len(), 2, "Should have 2 methods: {:?}", methods);

        let method_names: Vec<_> = methods.iter().map(|m| m.name.as_str()).collect();
        assert!(method_names.contains(&"__init__"));
        assert!(method_names.contains(&"speak"));
    }

    #[test]
    fn test_extract_typescript_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
export function add(a: number, b: number): number {
    return a + b;
}

export const multiply = (a: number, b: number): number => a * b;
"#;
        let result = engine.extract_file("test.ts", source);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "add")
            .expect("Should have add function");
        assert!(func.is_exported, "export function should be exported");
    }

    #[test]
    fn test_extract_go_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
package main

import "fmt"

func main() {
    fmt.Println("Hello, World!")
}
"#;
        let result = engine.extract_file("test.go", source);

        assert!(result.errors.is_empty(), "Should have no errors: {:?}", result.errors);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "main")
            .expect("Should have main function");
        assert_eq!(func.name, "main");
    }

    #[test]
    fn test_extract_go_struct_method() {
        let engine = ExtractionEngine::new();
        let source = r#"
package main

type Server struct {
    addr string
}

func (s *Server) Start() error {
    return nil
}
"#;
        let result = engine.extract_file("test.go", source);

        let struct_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct && n.name == "Server")
            .expect("Should have Server struct");

        let method = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Method && n.name == "Start")
            .expect("Should have Start method");
        assert_eq!(method.qualified_name, "Server::Start");

        // 应有 contains 边从 struct 到 method
        let contains_edge = result
            .edges
            .iter()
            .find(|e| e.kind == EdgeKind::Contains && e.source == struct_node.id && e.target == method.id);
        assert!(contains_edge.is_some(), "Should have contains edge from struct to method");
    }

    #[test]
    fn test_unsupported_language() {
        let engine = ExtractionEngine::new();
        let result = engine.extract_file("test.txt", "hello world");
        assert!(!result.errors.is_empty(), "Should have error for unsupported language");
        assert_eq!(result.errors[0].code, Some("unsupported_language".to_string()));
    }

    #[test]
    fn test_file_node_always_created() {
        let engine = ExtractionEngine::new();
        let result = engine.extract_file("test.rs", "");
        let file_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::File)
            .expect("Should always have a file node");
        assert_eq!(file_node.name, "test.rs");
        assert_eq!(file_node.file_path, "test.rs");
    }

    #[test]
    fn test_qualified_name_hierarchy() {
        let engine = ExtractionEngine::new();
        let source = r#"
pub struct Point {
    pub x: f64,
}

impl Point {
    pub fn new(x: f64) -> Self {
        Self { x }
    }
}
"#;
        let result = engine.extract_file("test.rs", source);

        let struct_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct)
            .unwrap();
        let method = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Method)
            .unwrap();
        let field = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Field)
            .unwrap();

        // 限定名应反映层级关系
        assert_eq!(struct_node.qualified_name, "Point");
        assert_eq!(method.qualified_name, "Point::new");
        assert_eq!(field.qualified_name, "Point::x");
    }

    #[test]
    fn test_call_extraction() {
        let engine = ExtractionEngine::new();
        let source = r#"
fn caller() {
    callee();
    helper.process();
}
"#;
        let result = engine.extract_file("test.rs", source);

        let calls: Vec<_> = result
            .unresolved_references
            .iter()
            .filter(|r| r.reference_kind == "calls")
            .collect();
        assert!(!calls.is_empty(), "Should have call references: {:?}", calls);

        let call_names: Vec<_> = calls.iter().map(|c| c.reference_name.as_str()).collect();
        assert!(
            call_names.iter().any(|n| n.contains("callee")),
            "Should have callee call: {:?}",
            call_names
        );
    }

    #[test]
    fn test_extract_arkts_ets_file() {
        let engine = ExtractionEngine::new();
        // ArkTS（HarmonyOS）复用 TypeScript 语法与提取器
        let source = r#"
export class Greeter {
  name: string = ""
  greet(prefix: string): string {
    return prefix + this.name
  }
}
function helper(): void { }
"#;
        let result = engine.extract_file("test.ets", source);
        assert!(result.errors.is_empty(), "ArkTS errors: {:?}", result.errors);

        let class_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class)
            .expect("Should have class node");
        assert_eq!(class_node.name, "Greeter");
        assert!(class_node.is_exported, "exported class should be exported");

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "helper")
            .expect("Should have helper function");
        assert_eq!(func.name, "helper");
    }

    #[test]
    fn test_extract_r_function() {
        let engine = ExtractionEngine::new();
        let source = r#"
add_two <- function(x, y) {
  x + y
}
"#;
        let result = engine.extract_file("test.R", source);
        assert!(result.errors.is_empty(), "R errors: {:?}", result.errors);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("Should have function node");
        // R 函数名在父节点 binary_operator 左侧 identifier
        assert_eq!(func.name, "add_two");
    }

    #[test]
    fn test_extract_scala_class_and_object() {
        let engine = ExtractionEngine::new();
        let source = r#"
class Greeter(name: String) {
  def greet(prefix: String): String = prefix + name
}
object Main {
  def main(args: Array[String]): Unit = {
    println("hi")
  }
}
trait Shape {
  def area(): Double
}
"#;
        let result = engine.extract_file("test.scala", source);
        assert!(result.errors.is_empty(), "Scala errors: {:?}", result.errors);

        let class_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class && n.name == "Greeter")
            .expect("Should have Greeter class");
        assert_eq!(class_node.name, "Greeter");

        let obj = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class && n.name == "Main")
            .expect("Should have Main object");
        assert_eq!(obj.name, "Main");

        let trait_node = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Interface)
            .expect("Should have trait/interface node");
        assert_eq!(trait_node.name, "Shape");
    }

    #[test]
    fn test_extract_bash_function_and_variables() {
        let engine = ExtractionEngine::new();
        let source = r#"
greet() {
  echo "hello $1"
}
foo=bar
export BAZ=qux
"#;
        let result = engine.extract_file("test.sh", source);
        assert!(result.errors.is_empty(), "Bash errors: {:?}", result.errors);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("Should have function node");
        assert_eq!(func.name, "greet");

        let vars: Vec<_> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Variable)
            .collect();
        assert!(!vars.is_empty(), "Should have variable nodes: {:?}", vars);
        let var_names: Vec<_> = vars.iter().map(|v| v.name.as_str()).collect();
        assert!(var_names.contains(&"foo"), "foo var: {:?}", var_names);
        assert!(var_names.contains(&"BAZ"), "BAZ var (exported): {:?}", var_names);
    }

    #[test]
    fn test_extract_haskell_function_and_import() {
        let engine = ExtractionEngine::new();
        let source = r#"
module Main where
import Data.List (sort)
greet :: String -> String
greet name = "Hello, " ++ name
data Point = Point Int Int
class Shape a where
  area :: a -> Double
"#;
        let result = engine.extract_file("test.hs", source);
        assert!(result.errors.is_empty(), "Haskell errors: {:?}", result.errors);

        let func = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "greet")
            .unwrap_or_else(|| {
                let all: Vec<_> = result
                    .nodes
                    .iter()
                    .map(|n| format!("{:?}/{}", n.kind, n.name))
                    .collect();
                panic!("no greet function. all nodes: {:?}", all)
            });
        assert_eq!(func.name, "greet");

        let imp = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Import)
            .expect("Should have import node");
        assert_eq!(imp.name, "Data.List");

        let st = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Struct && n.name == "Point")
            .expect("Should have Point data type");
        assert_eq!(st.name, "Point");

        let cls = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class && n.name == "Shape")
            .expect("Should have Shape typeclass");
        assert_eq!(cls.name, "Shape");
    }
}
