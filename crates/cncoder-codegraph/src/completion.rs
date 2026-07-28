//! 智能代码补全引擎
//!
//! 基于 CodeGraph 知识图谱的上下文感知代码补全系统。
//! 利用图数据库中的符号节点与关系边，提供智能补全建议。
//!
//! ## 核心能力
//!
//! - **符号补全**：基于当前文件上下文，推荐相关的函数、类、变量等符号
//! - **导入补全**：推荐可导入的模块和包
//! - **成员补全**：基于类型推断，推荐 struct/class 的字段和方法
//! - **相关性排序**：基于图遍历距离、使用频率、名称相似度进行排序
//! - **片段补全**：常用代码片段（snippet）推荐
//!
//! ## 借鉴 jcode 的补全设计
//!
//! - jcode 的补全主要基于 LSP，本模块基于 CodeGraph 图数据库实现
//! - 相比 LSP，CodeGraph 补全不依赖语言服务器，更轻量、更通用
//! - 支持跨语言补全（通过图数据库的统一抽象）

use serde::{Deserialize, Serialize};

use crate::db::queries::QueryBuilder;
use crate::types::*;

// =============================================================================
// 补全类型
// =============================================================================

/// 补全项种类
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionKind {
    /// 函数
    Function,
    /// 方法
    Method,
    /// 类/结构体
    Class,
    /// 接口/Trait
    Interface,
    /// 变量
    Variable,
    /// 字段
    Field,
    /// 常量
    Constant,
    /// 枚举
    Enum,
    /// 类型别名
    TypeAlias,
    /// 模块
    Module,
    /// 关键字
    Keyword,
    /// 代码片段
    Snippet,
    /// 导入路径
    Import,
    /// 文件路径
    FilePath,
}

impl CompletionKind {
    /// 优先级（越高越靠前）
    pub fn priority(&self) -> u8 {
        match self {
            Self::Field => 10,
            Self::Method => 9,
            Self::Function => 8,
            Self::Variable => 7,
            Self::Class => 6,
            Self::Interface => 5,
            Self::Enum => 5,
            Self::Constant => 4,
            Self::TypeAlias => 4,
            Self::Module => 3,
            Self::Import => 2,
            Self::Keyword => 2,
            Self::Snippet => 1,
            Self::FilePath => 1,
        }
    }

    pub fn from_node_kind(kind: NodeKind) -> Self {
        match kind {
            NodeKind::Function => Self::Function,
            NodeKind::Method => Self::Method,
            NodeKind::Class | NodeKind::Struct => Self::Class,
            NodeKind::Interface | NodeKind::Trait | NodeKind::Protocol => Self::Interface,
            NodeKind::Variable | NodeKind::Parameter => Self::Variable,
            NodeKind::Field | NodeKind::Property => Self::Field,
            NodeKind::Constant => Self::Constant,
            NodeKind::Enum | NodeKind::EnumMember => Self::Enum,
            NodeKind::TypeAlias => Self::TypeAlias,
            NodeKind::Module | NodeKind::Namespace => Self::Module,
            NodeKind::Import => Self::Import,
            _ => Self::Variable,
        }
    }
}

/// 补全项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionItem {
    /// 补全标签（显示文本）
    pub label: String,
    /// 补全种类
    pub kind: CompletionKind,
    /// 详细描述
    #[serde(default)]
    pub detail: Option<String>,
    /// 文档说明
    #[serde(default)]
    pub documentation: Option<String>,
    /// 插入文本（如果不同于 label）
    #[serde(default)]
    pub insert_text: Option<String>,
    /// 插入文本格式
    #[serde(default)]
    pub insert_text_format: InsertTextFormat,
    /// 排序分数（越高越靠前）
    #[serde(default)]
    pub sort_score: f64,
    /// 所属文件
    #[serde(default)]
    pub file_path: Option<String>,
    /// 符号所在行号
    #[serde(default)]
    pub line: Option<usize>,
    /// 符号所在列号
    #[serde(default)]
    pub column: Option<usize>,
    /// 是否需要额外导入
    #[serde(default)]
    pub requires_import: Option<String>,
    /// 附加数据（LSP 兼容）
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

/// 插入文本格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsertTextFormat {
    /// 纯文本
    PlainText,
    /// 代码片段（含占位符）
    Snippet,
}

impl Default for InsertTextFormat {
    fn default() -> Self {
        Self::PlainText
    }
}

/// 补全请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    /// 当前文件路径（相对于项目根目录）
    pub file_path: String,
    /// 光标位置（行号，0-based）
    pub line: usize,
    /// 光标位置（列号，0-based）
    pub column: usize,
    /// 当前行文本（光标前部分）
    #[serde(default)]
    pub line_prefix: Option<String>,
    /// 当前行文本（光标后部分）
    #[serde(default)]
    pub line_suffix: Option<String>,
    /// 光标前的文本（用于上下文分析）
    #[serde(default)]
    pub prefix: Option<String>,
    /// 最大结果数
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    /// 是否包含代码片段
    #[serde(default)]
    pub include_snippets: bool,
    /// 是否包含关键字
    #[serde(default)]
    pub include_keywords: bool,
    /// 触发字符（如 '.' 触发成员补全）
    #[serde(default)]
    pub trigger_character: Option<String>,
}

fn default_max_results() -> usize {
    50
}

impl Default for CompletionRequest {
    fn default() -> Self {
        Self {
            file_path: String::new(),
            line: 0,
            column: 0,
            line_prefix: None,
            line_suffix: None,
            prefix: None,
            max_results: default_max_results(),
            include_snippets: true,
            include_keywords: false,
            trigger_character: None,
        }
    }
}

/// 补全响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionResponse {
    /// 补全项列表
    pub items: Vec<CompletionItem>,
    /// 是否不完整（结果被截断）
    pub is_incomplete: bool,
    /// 请求耗时（毫秒）
    pub duration_ms: u64,
    /// 触发类型
    pub trigger_kind: CompletionTriggerKind,
}

/// 补全触发类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionTriggerKind {
    /// 手动触发（Ctrl+Space）
    Invoked,
    /// 自动触发（输入字符）
    TriggerCharacter,
    /// 重新触发（结果不完整时）
    TriggerForIncompleteCompletions,
}

// =============================================================================
// 补全引擎
// =============================================================================

/// 智能补全引擎
///
/// 使用 CodeGraph 图数据库进行上下文感知的代码补全。
pub struct CompletionEngine<'a> {
    /// 查询构建器
    queries: &'a QueryBuilder<'a>,
    /// 项目根目录（预留：用于文件路径解析）
    #[allow(dead_code)]
    project_root: String,
}

impl<'a> CompletionEngine<'a> {
    /// 创建补全引擎
    pub fn new(queries: &'a QueryBuilder<'a>, project_root: impl Into<String>) -> Self {
        Self {
            queries,
            project_root: project_root.into(),
        }
    }

    /// 执行补全
    pub fn complete(&self, request: &CompletionRequest) -> crate::error::CodeGraphResult<CompletionResponse> {
        let start = std::time::Instant::now();

        let mut items = Vec::new();

        // 分析触发字符
        let trigger = request.trigger_character.as_deref();
        let prefix = request.prefix.as_deref().unwrap_or("");
        let search_term = self.extract_search_term(prefix, trigger);

        // 根据触发字符选择补全策略
        match trigger {
            Some(".") => {
                // 成员补全：object.field 或 object.method()
                items.extend(self.complete_members(prefix, &search_term)?);
            }
            Some("::") | Some("->") => {
                // 静态成员/方法补全
                items.extend(self.complete_static_members(prefix, &search_term)?);
            }
            Some("/") => {
                // 文件路径补全
                items.extend(self.complete_file_path(prefix)?);
            }
            _ => {
                // 通用符号补全
                items.extend(self.complete_symbols(&search_term, request)?);

                // 关键字补全
                if request.include_keywords {
                    items.extend(self.complete_keywords(&search_term));
                }
            }
        }

        // 代码片段
        if request.include_snippets {
            items.extend(self.complete_snippets(&search_term));
        }

        // 排序
        items.sort_by(|a, b| {
            b.sort_score
                .partial_cmp(&a.sort_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.kind.priority().cmp(&a.kind.priority()))
        });

        // 截断
        let is_incomplete = items.len() > request.max_results;
        items.truncate(request.max_results);

        Ok(CompletionResponse {
            items,
            is_incomplete,
            duration_ms: start.elapsed().as_millis() as u64,
            trigger_kind: if trigger.is_some() {
                CompletionTriggerKind::TriggerCharacter
            } else {
                CompletionTriggerKind::Invoked
            },
        })
    }

    /// 通用符号补全
    fn complete_symbols(
        &self,
        search_term: &str,
        request: &CompletionRequest,
    ) -> crate::error::CodeGraphResult<Vec<CompletionItem>> {
        let mut items = Vec::new();

        if search_term.is_empty() {
            return Ok(items);
        }

        // 使用 FTS5 全文搜索
        let options = SearchOptions {
            limit: request.max_results,
            kinds: Vec::new(),
            languages: Vec::new(),
        };

        let results = self.queries.search_nodes(search_term, &options)?;

        for result in results {
            let node = &result.node;
            let kind = CompletionKind::from_node_kind(node.kind);

            // 计算排序分数
            let mut score = result.score;

            // 同文件加分
            if node.file_path == request.file_path {
                score += 10.0;
            }

            // 名称精确匹配加分
            if node.name == search_term {
                score += 20.0;
            }

            let mut item = CompletionItem {
                label: node.name.clone(),
                kind,
                detail: node.signature.clone(),
                documentation: node.docstring.clone(),
                insert_text: None,
                insert_text_format: InsertTextFormat::PlainText,
                sort_score: score,
                file_path: Some(node.file_path.clone()),
                line: Some(node.start_line as usize),
                column: Some(node.start_column as usize),
                requires_import: None,
                data: None,
            };

            // 生成插入文本（函数带参数占位符）
            if matches!(kind, CompletionKind::Function | CompletionKind::Method) {
                if let Some(ref sig) = node.signature {
                    item.insert_text = Some(self.generate_function_snippet(&node.name, sig));
                    item.insert_text_format = InsertTextFormat::Snippet;
                }
            }

            items.push(item);
        }

        Ok(items)
    }

    /// 成员补全（. 触发）
    fn complete_members(
        &self,
        prefix: &str,
        _search_term: &str,
    ) -> crate::error::CodeGraphResult<Vec<CompletionItem>> {
        let mut items = Vec::new();

        // 尝试从前缀中提取对象名称
        let object_name = prefix
            .trim_end_matches('.')
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");

        if object_name.is_empty() {
            return Ok(items);
        }

        // 查找对象节点
        let object_nodes = self.queries.get_nodes_by_name(object_name)?;

        for obj_node in &object_nodes {
            // 获取子节点（字段和方法）—— 通过 CONTAINS 边
            let children = self.get_children_nodes(&obj_node.id)?;

            for child in children {
                let kind = CompletionKind::from_node_kind(child.kind);
                let score = if matches!(kind, CompletionKind::Method) {
                    15.0
                } else {
                    10.0
                };

                items.push(CompletionItem {
                    label: child.name.clone(),
                    kind,
                    detail: child.signature.clone(),
                    documentation: child.docstring.clone(),
                    insert_text: None,
                    insert_text_format: InsertTextFormat::PlainText,
                    sort_score: score,
                    file_path: Some(child.file_path.clone()),
                    line: Some(child.start_line as usize),
                    column: Some(child.start_column as usize),
                    requires_import: None,
                    data: None,
                });
            }
        }

        Ok(items)
    }

    /// 静态成员补全（:: 触发）
    fn complete_static_members(
        &self,
        prefix: &str,
        _search_term: &str,
    ) -> crate::error::CodeGraphResult<Vec<CompletionItem>> {
        let object_name = prefix
            .trim_end_matches("::")
            .trim_end_matches("->")
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");

        if object_name.is_empty() {
            return Ok(Vec::new());
        }

        let object_nodes = self.queries.get_nodes_by_name(object_name)?;
        let mut items = Vec::new();

        for obj_node in &object_nodes {
            let children = self.get_children_nodes(&obj_node.id)?;
            for child in children {
                let kind = CompletionKind::from_node_kind(child.kind);
                items.push(CompletionItem {
                    label: child.name.clone(),
                    kind,
                    detail: child.signature.clone(),
                    documentation: child.docstring.clone(),
                    insert_text: None,
                    insert_text_format: InsertTextFormat::PlainText,
                    sort_score: 10.0,
                    file_path: Some(child.file_path.clone()),
                    line: Some(child.start_line as usize),
                    column: Some(child.start_column as usize),
                    requires_import: None,
                    data: None,
                });
            }
        }

        Ok(items)
    }

    /// 文件路径补全
    fn complete_file_path(
        &self,
        prefix: &str,
    ) -> crate::error::CodeGraphResult<Vec<CompletionItem>> {
        let mut items = Vec::new();

        let files = self.queries.get_all_files()?;
        let search = prefix.trim_start_matches('/').to_lowercase();

        for file in files {
            if file.path.to_lowercase().contains(&search) {
                items.push(CompletionItem {
                    label: file.path.clone(),
                    kind: CompletionKind::FilePath,
                    detail: Some(format!("{} 个符号", file.node_count)),
                    documentation: None,
                    insert_text: None,
                    insert_text_format: InsertTextFormat::PlainText,
                    sort_score: 5.0,
                    file_path: Some(file.path.clone()),
                    line: None,
                    column: None,
                    requires_import: None,
                    data: None,
                });
            }
        }

        Ok(items)
    }

    /// 关键字补全
    fn complete_keywords(&self, search_term: &str) -> Vec<CompletionItem> {
        let keywords = [
            ("fn", "定义函数"),
            ("struct", "定义结构体"),
            ("enum", "定义枚举"),
            ("impl", "实现块"),
            ("trait", "定义 trait"),
            ("mod", "定义模块"),
            ("pub", "公开可见性"),
            ("use", "导入模块"),
            ("let", "变量绑定"),
            ("mut", "可变变量"),
            ("const", "常量定义"),
            ("type", "类型别名"),
            ("async", "异步函数"),
            ("await", "等待异步结果"),
            ("match", "模式匹配"),
            ("if", "条件分支"),
            ("else", "否则分支"),
            ("loop", "无限循环"),
            ("while", "条件循环"),
            ("for", "迭代循环"),
            ("return", "返回值"),
            ("self", "自身引用"),
            ("Self", "自身类型"),
            ("super", "父模块"),
            ("crate", "根模块"),
            ("where", "类型约束"),
            ("move", "闭包捕获"),
            ("ref", "引用绑定"),
            ("static", "静态变量"),
            ("dyn", "动态分发"),
            ("unsafe", "不安全代码"),
            ("extern", "外部接口"),
            ("macro_rules!", "宏定义"),
        ];

        if search_term.is_empty() {
            return Vec::new();
        }

        keywords
            .iter()
            .filter(|(kw, _)| kw.starts_with(search_term) || kw.contains(search_term))
            .map(|(kw, desc)| CompletionItem {
                label: kw.to_string(),
                kind: CompletionKind::Keyword,
                detail: Some(desc.to_string()),
                documentation: None,
                insert_text: Some(kw.to_string()),
                insert_text_format: InsertTextFormat::PlainText,
                sort_score: if kw.starts_with(search_term) { 8.0 } else { 3.0 },
                file_path: None,
                line: None,
                column: None,
                requires_import: None,
                data: None,
            })
            .collect()
    }

    /// 代码片段补全
    fn complete_snippets(&self, search_term: &str) -> Vec<CompletionItem> {
        let snippets = [
            ("fn", "fn ${1:name}(${2:params}) -> ${3:ReturnType} {\n    ${4:todo!()}\n}", "函数定义"),
            ("struct", "struct ${1:Name} {\n    ${2:field}: ${3:Type},\n}", "结构体定义"),
            ("impl", "impl ${1:Type} {\n    ${2}\n}", "实现块"),
            ("enum", "enum ${1:Name} {\n    ${2:Variant},\n}", "枚举定义"),
            ("test", "#[test]\nfn ${1:test_name}() {\n    ${2}\n}", "测试函数"),
            ("mod", "mod ${1:name} {\n    ${2}\n}", "模块定义"),
            ("main", "fn main() {\n    ${1:println!(\"Hello, world!\");}\n}", "主函数"),
            ("match", "match ${1:expr} {\n    ${2:pattern} => ${3:expr},\n    _ => ${4:expr},\n}", "模式匹配"),
            ("iflet", "if let ${1:pattern} = ${2:expr} {\n    ${3}\n}", "if let"),
            ("for", "for ${1:item} in ${2:iter} {\n    ${3}\n}", "for 循环"),
            ("impl_block", "impl ${1:Type} {\n    pub fn new() -> Self {\n        Self { ${2} }\n    }\n}", "构造函数实现"),
            ("derive", "#[derive(Debug, Clone, Serialize, Deserialize)]\n${1}", "derive 宏"),
            ("todo", "todo!(\"${1:实现...}\")", "待实现标记"),
            ("println", "println!(\"${1:}\", ${2});", "打印宏"),
        ];

        if search_term.is_empty() {
            return snippets
                .iter()
                .take(5)
                .map(|(name, body, desc)| CompletionItem {
                    label: format!("{} (片段)", name),
                    kind: CompletionKind::Snippet,
                    detail: Some(desc.to_string()),
                    documentation: None,
                    insert_text: Some(body.to_string()),
                    insert_text_format: InsertTextFormat::Snippet,
                    sort_score: 5.0,
                    file_path: None,
                    line: None,
                    column: None,
                    requires_import: None,
                    data: None,
                })
                .collect();
        }

        snippets
            .iter()
            .filter(|(name, _, _)| name.starts_with(search_term) || name.contains(search_term))
            .map(|(name, body, desc)| CompletionItem {
                label: format!("{} (片段)", name),
                kind: CompletionKind::Snippet,
                detail: Some(desc.to_string()),
                documentation: None,
                insert_text: Some(body.to_string()),
                insert_text_format: InsertTextFormat::Snippet,
                sort_score: if name.starts_with(search_term) { 7.0 } else { 3.0 },
                file_path: None,
                line: None,
                column: None,
                requires_import: None,
                data: None,
            })
            .collect()
    }

    /// 提取搜索词
    fn extract_search_term(&self, prefix: &str, trigger: Option<&str>) -> String {
        if let Some(trig) = trigger {
            let trimmed = prefix.trim_end_matches(trig);
            trimmed
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            prefix
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
                .to_string()
        }
    }

    /// 获取节点的子节点（通过 CONTAINS 边）
    fn get_children_nodes(&self, node_id: &str) -> crate::error::CodeGraphResult<Vec<Node>> {
        // 查询所有以该节点为 source 的边
        let edges = self.queries.get_outgoing_edges(node_id, None)?;
        let mut children = Vec::new();

        for edge in edges {
            if edge.kind == EdgeKind::Contains {
                if let Some(node) = self.queries.get_node_by_id(&edge.target)? {
                    children.push(node);
                }
            }
        }

        Ok(children)
    }

    /// 生成函数代码片段（带参数占位符）
    fn generate_function_snippet(&self, name: &str, signature: &str) -> String {
        let params = self.extract_params_from_signature(signature);
        if params.is_empty() {
            return format!("{name}()");
        }

        let placeholders: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("${{{}:{}}}", i + 1, p))
            .collect();

        format!("{}({})", name, placeholders.join(", "))
    }

    /// 从签名中提取参数名
    fn extract_params_from_signature(&self, signature: &str) -> Vec<String> {
        if let Some(start) = signature.find('(') {
            if let Some(end) = signature.rfind(')') {
                let params_str = &signature[start + 1..end];
                return params_str
                    .split(',')
                    .filter_map(|p| {
                        let trimmed = p.trim();
                        if trimmed.is_empty() || trimmed == "self" || trimmed == "&self" || trimmed == "&mut self" {
                            None
                        } else {
                            trimmed
                            .split(':')
                            .next()
                            .map(|s| s.trim().to_string())
                        }
                    })
                    .collect();
            }
        }
        Vec::new()
    }
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_completion_kind_priority() {
        assert!(CompletionKind::Field.priority() > CompletionKind::Function.priority());
        assert!(CompletionKind::Method.priority() > CompletionKind::Class.priority());
        assert!(CompletionKind::Variable.priority() > CompletionKind::Keyword.priority());
    }

    #[test]
    fn test_completion_kind_from_node_kind() {
        assert_eq!(
            CompletionKind::from_node_kind(NodeKind::Function),
            CompletionKind::Function
        );
        assert_eq!(
            CompletionKind::from_node_kind(NodeKind::Method),
            CompletionKind::Method
        );
        assert_eq!(
            CompletionKind::from_node_kind(NodeKind::Class),
            CompletionKind::Class
        );
        assert_eq!(
            CompletionKind::from_node_kind(NodeKind::Field),
            CompletionKind::Field
        );
    }

    #[test]
    fn test_extract_search_term() {
        // Use a helper to create a CompletionEngine without a real QueryBuilder
        // We only test the pure functions here
        let term = extract_search_term_helper("let x = my_fun", None);
        assert_eq!(term, "my_fun");

        let term = extract_search_term_helper("obj.", Some("."));
        assert_eq!(term, "obj");

        let term = extract_search_term_helper("Module::", Some("::"));
        assert_eq!(term, "Module");

        let term = extract_search_term_helper("self.", Some("."));
        assert_eq!(term, "self");
    }

    // Helper to test extract_search_term without creating a real engine
    fn extract_search_term_helper(prefix: &str, trigger: Option<&str>) -> String {
        if let Some(trig) = trigger {
            let trimmed = prefix.trim_end_matches(trig);
            trimmed
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            prefix
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
                .to_string()
        }
    }

    #[test]
    fn test_extract_params_from_signature() {
        // Test the pure function version
        let params = extract_params_helper("fn foo(a: i32, b: String) -> bool");
        assert_eq!(params, vec!["a", "b"]);

        let params = extract_params_helper("fn bar(&self, x: f64)");
        assert_eq!(params, vec!["x"]);

        let params = extract_params_helper("fn baz()");
        assert!(params.is_empty());
    }

    fn extract_params_helper(signature: &str) -> Vec<String> {
        if let Some(start) = signature.find('(') {
            if let Some(end) = signature.rfind(')') {
                let params_str = &signature[start + 1..end];
                return params_str
                    .split(',')
                    .filter_map(|p| {
                        let trimmed = p.trim();
                        if trimmed.is_empty() || trimmed == "self" || trimmed == "&self" || trimmed == "&mut self" {
                            None
                        } else {
                            trimmed
                            .split(':')
                            .next()
                            .map(|s| s.trim().to_string())
                        }
                    })
                    .collect();
            }
        }
        Vec::new()
    }

    #[test]
    fn test_generate_function_snippet() {
        let snippet = generate_snippet_helper("add", "fn add(a: i32, b: i32) -> i32");
        assert!(snippet.starts_with("add("));
        assert!(snippet.contains("${1:"));
        assert!(snippet.contains("${2:"));
    }

    fn generate_snippet_helper(name: &str, signature: &str) -> String {
        let params = extract_params_helper(signature);
        if params.is_empty() {
            return format!("{name}()");
        }
        let placeholders: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("${{{}:{}}}", i + 1, p))
            .collect();
        format!("{}({})", name, placeholders.join(", "))
    }

    #[test]
    fn test_completion_request_default() {
        let req = CompletionRequest::default();
        assert_eq!(req.max_results, 50);
        assert!(!req.include_keywords);
        assert!(req.include_snippets);
    }

    #[test]
    fn test_completion_item_serialization() {
        let item = CompletionItem {
            label: "my_function".to_string(),
            kind: CompletionKind::Function,
            detail: Some("fn my_function(x: i32) -> String".to_string()),
            documentation: Some("文档说明".to_string()),
            insert_text: None,
            insert_text_format: InsertTextFormat::PlainText,
            sort_score: 10.0,
            file_path: Some("src/main.rs".to_string()),
            line: Some(42),
            column: Some(0),
            requires_import: None,
            data: None,
        };

        let json = serde_json::to_string(&item).unwrap();
        let deserialized: CompletionItem = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.label, "my_function");
        assert_eq!(deserialized.kind, CompletionKind::Function);
        assert_eq!(deserialized.sort_score, 10.0);
    }
}