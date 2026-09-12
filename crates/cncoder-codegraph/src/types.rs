//! 知识图谱核心类型定义
//!
//! 对应 codegraph 的 src/types.ts

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ── NodeKind：21 种节点类型 ──

/// 知识图谱中的节点类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    File,
    Module,
    Class,
    Struct,
    Interface,
    Trait,
    Protocol,
    Function,
    Method,
    Property,
    Field,
    Variable,
    Constant,
    Enum,
    EnumMember,
    TypeAlias,
    Namespace,
    Parameter,
    Import,
    Export,
    Route,
    Component,
}

impl NodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeKind::File => "file",
            NodeKind::Module => "module",
            NodeKind::Class => "class",
            NodeKind::Struct => "struct",
            NodeKind::Interface => "interface",
            NodeKind::Trait => "trait",
            NodeKind::Protocol => "protocol",
            NodeKind::Function => "function",
            NodeKind::Method => "method",
            NodeKind::Property => "property",
            NodeKind::Field => "field",
            NodeKind::Variable => "variable",
            NodeKind::Constant => "constant",
            NodeKind::Enum => "enum",
            NodeKind::EnumMember => "enum_member",
            NodeKind::TypeAlias => "type_alias",
            NodeKind::Namespace => "namespace",
            NodeKind::Parameter => "parameter",
            NodeKind::Import => "import",
            NodeKind::Export => "export",
            NodeKind::Route => "route",
            NodeKind::Component => "component",
        }
    }

    pub fn is_container(&self) -> bool {
        matches!(
            self,
            NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Protocol
                | NodeKind::Module
                | NodeKind::Enum
                | NodeKind::Namespace
                | NodeKind::File
        )
    }
}

impl std::str::FromStr for NodeKind {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "file" => Ok(Self::File),
            "module" => Ok(Self::Module),
            "class" => Ok(Self::Class),
            "struct" => Ok(Self::Struct),
            "interface" => Ok(Self::Interface),
            "trait" => Ok(Self::Trait),
            "protocol" => Ok(Self::Protocol),
            "function" => Ok(Self::Function),
            "method" => Ok(Self::Method),
            "property" => Ok(Self::Property),
            "field" => Ok(Self::Field),
            "variable" => Ok(Self::Variable),
            "constant" => Ok(Self::Constant),
            "enum" => Ok(Self::Enum),
            "enum_member" => Ok(Self::EnumMember),
            "type_alias" => Ok(Self::TypeAlias),
            "namespace" => Ok(Self::Namespace),
            "parameter" => Ok(Self::Parameter),
            "import" => Ok(Self::Import),
            "export" => Ok(Self::Export),
            "route" => Ok(Self::Route),
            "component" => Ok(Self::Component),
            _ => Err("unknown NodeKind"),
        }
    }
}

// ── EdgeKind：12 种边类型 ──

/// 知识图谱中的边类型（节点间关系）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Contains,
    Calls,
    Imports,
    Exports,
    Extends,
    Implements,
    References,
    TypeOf,
    Returns,
    Instantiates,
    Overrides,
    Decorates,
}

impl EdgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EdgeKind::Contains => "contains",
            EdgeKind::Calls => "calls",
            EdgeKind::Imports => "imports",
            EdgeKind::Exports => "exports",
            EdgeKind::Extends => "extends",
            EdgeKind::Implements => "implements",
            EdgeKind::References => "references",
            EdgeKind::TypeOf => "type_of",
            EdgeKind::Returns => "returns",
            EdgeKind::Instantiates => "instantiates",
            EdgeKind::Overrides => "overrides",
            EdgeKind::Decorates => "decorates",
        }
    }
}

impl std::str::FromStr for EdgeKind {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "contains" => Ok(Self::Contains),
            "calls" => Ok(Self::Calls),
            "imports" => Ok(Self::Imports),
            "exports" => Ok(Self::Exports),
            "extends" => Ok(Self::Extends),
            "implements" => Ok(Self::Implements),
            "references" => Ok(Self::References),
            "type_of" => Ok(Self::TypeOf),
            "returns" => Ok(Self::Returns),
            "instantiates" => Ok(Self::Instantiates),
            "overrides" => Ok(Self::Overrides),
            "decorates" => Ok(Self::Decorates),
            _ => Err("unknown EdgeKind"),
        }
    }
}

// ── Language ──

/// 支持的编程语言
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    TypeScript,
    Tsx,
    JavaScript,
    Jsx,
    Python,
    Go,
    Rust,
    Java,
    C,
    Cpp,
    Php,
    Html,
    CSharp,
    Ruby,
    Swift,
    Kotlin,
    Dart,
    Lua,
    ArkTs,
    R,
    Scala,
    ObjectiveC,
    Sql,
    Bash,
    Perl,
    Haskell,
    Zig,
    Unknown,
}

impl Language {
    pub fn as_str(&self) -> &'static str {
        match self {
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
            Language::JavaScript => "javascript",
            Language::Jsx => "jsx",
            Language::Python => "python",
            Language::Go => "go",
            Language::Rust => "rust",
            Language::Java => "java",
            Language::C => "c",
            Language::Cpp => "cpp",
            Language::Php => "php",
            Language::Html => "html",
            Language::CSharp => "csharp",
            Language::Ruby => "ruby",
            Language::Swift => "swift",
            Language::Kotlin => "kotlin",
            Language::Dart => "dart",
            Language::Lua => "lua",
            Language::ArkTs => "arkts",
            Language::R => "r",
            Language::Scala => "scala",
            Language::ObjectiveC => "objective_c",
            Language::Sql => "sql",
            Language::Bash => "bash",
            Language::Perl => "perl",
            Language::Haskell => "haskell",
            Language::Zig => "zig",
            Language::Unknown => "unknown",
        }
    }
}

impl std::str::FromStr for Language {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "typescript" => Ok(Self::TypeScript),
            "tsx" => Ok(Self::Tsx),
            "javascript" => Ok(Self::JavaScript),
            "jsx" => Ok(Self::Jsx),
            "python" => Ok(Self::Python),
            "go" => Ok(Self::Go),
            "rust" => Ok(Self::Rust),
            "java" => Ok(Self::Java),
            "c" => Ok(Self::C),
            "cpp" => Ok(Self::Cpp),
            "php" => Ok(Self::Php),
            "html" => Ok(Self::Html),
            "csharp" | "c#" => Ok(Self::CSharp),
            "ruby" => Ok(Self::Ruby),
            "swift" => Ok(Self::Swift),
            "kotlin" => Ok(Self::Kotlin),
            "dart" => Ok(Self::Dart),
            "lua" => Ok(Self::Lua),
            "arkts" => Ok(Self::ArkTs),
            "r" => Ok(Self::R),
            "scala" => Ok(Self::Scala),
            "objective_c" | "objectivec" | "objc" => Ok(Self::ObjectiveC),
            "sql" => Ok(Self::Sql),
            "bash" | "shell" | "sh" => Ok(Self::Bash),
            "perl" => Ok(Self::Perl),
            "haskell" => Ok(Self::Haskell),
            "zig" => Ok(Self::Zig),
            _ => Ok(Self::Unknown),
        }
    }
}

// ── Visibility ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
    Protected,
    Internal,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Private => "private",
            Visibility::Protected => "protected",
            Visibility::Internal => "internal",
        }
    }
}

impl std::str::FromStr for Visibility {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "public" => Ok(Self::Public),
            "private" => Ok(Self::Private),
            "protected" => Ok(Self::Protected),
            "internal" => Ok(Self::Internal),
            _ => Err("unknown Visibility"),
        }
    }
}

// ── EdgeProvenance ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeProvenance {
    TreeSitter,
    Scip,
    Heuristic,
}

impl EdgeProvenance {
    pub fn as_str(&self) -> &'static str {
        match self {
            EdgeProvenance::TreeSitter => "tree-sitter",
            EdgeProvenance::Scip => "scip",
            EdgeProvenance::Heuristic => "heuristic",
        }
    }
}

// ── Node ──

/// 知识图谱节点，表示一个代码符号
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    pub file_path: String,
    pub language: Language,
    pub start_line: u32,
    pub end_line: u32,
    pub start_column: u32,
    pub end_column: u32,
    pub docstring: Option<String>,
    pub signature: Option<String>,
    pub visibility: Option<Visibility>,
    pub is_exported: bool,
    pub is_async: bool,
    pub is_static: bool,
    pub is_abstract: bool,
    pub decorators: Vec<String>,
    pub type_parameters: Vec<String>,
    pub return_type: Option<String>,
    pub updated_at: i64,
}

impl Default for Node {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: NodeKind::Variable,
            name: String::new(),
            qualified_name: String::new(),
            file_path: String::new(),
            language: Language::Unknown,
            start_line: 0,
            end_line: 0,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }
}

// ── Edge ──

/// 知识图谱边，表示两个节点间的关系
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub metadata: Option<serde_json::Value>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub provenance: Option<EdgeProvenance>,
}

impl Default for Edge {
    fn default() -> Self {
        Self {
            source: String::new(),
            target: String::new(),
            kind: EdgeKind::References,
            metadata: None,
            line: None,
            column: None,
            provenance: None,
        }
    }
}

// ── FileEntry ──

/// 已追踪文件的信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub content_hash: String,
    pub language: Language,
    pub size: u64,
    pub modified_at: i64,
    pub indexed_at: i64,
    pub node_count: u32,
    pub errors: Vec<ExtractionError>,
}

// ── ExtractionResult ──

/// 解析源文件的结果
#[derive(Debug, Clone, Default)]
pub struct ExtractionResult {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub unresolved_references: Vec<UnresolvedReference>,
    pub errors: Vec<ExtractionError>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractionError {
    pub message: String,
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub severity: ErrorSeverity,
    pub code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnresolvedReference {
    pub from_node_id: String,
    pub reference_name: String,
    pub reference_kind: String,
    pub line: u32,
    pub column: u32,
    pub candidates: Vec<String>,
    pub file_path: String,
    pub language: Language,
}

// ── 遍历与查询类型 ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalDirection {
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone)]
pub struct TraversalOptions {
    pub max_depth: usize,
    pub edge_kinds: Vec<EdgeKind>,
    pub node_kinds: Vec<NodeKind>,
    pub direction: TraversalDirection,
    pub limit: usize,
    pub include_start: bool,
}

impl Default for TraversalOptions {
    fn default() -> Self {
        Self {
            max_depth: usize::MAX,
            edge_kinds: Vec::new(),
            node_kinds: Vec::new(),
            direction: TraversalDirection::Outgoing,
            limit: 1000,
            include_start: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Subgraph {
    pub nodes: HashMap<String, Node>,
    pub edges: Vec<Edge>,
    pub roots: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub node: Node,
    pub score: f64,
    pub highlights: Vec<String>,
}

/// 架构漂移对比报告（git 两版本间文件变更 + 循环依赖影响）
#[derive(Debug, Clone, Default)]
pub struct ArchDiffReport {
    pub base: String,
    pub head: String,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
    pub circular_impact: Vec<Vec<String>>,
}

impl ArchDiffReport {
    /// 检查某文件是否已收录到循环依赖影响列表
    pub fn new_circular_contains(&self, file: &str) -> bool {
        self.circular_impact
            .iter()
            .any(|c| c.iter().any(|p| p == file))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStats {
    pub node_count: usize,
    pub edge_count: usize,
    pub file_count: usize,
    pub nodes_by_kind: HashMap<String, usize>,
    pub edges_by_kind: HashMap<String, usize>,
    pub files_by_language: HashMap<String, usize>,
    pub db_size_bytes: u64,
    pub last_updated: i64,
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub limit: usize,
    pub kinds: Vec<NodeKind>,
    pub languages: Vec<Language>,
    /// `path:` 过滤：file_path 不区分大小写子串（多值 OR'd）
    pub path_contains: Vec<String>,
    /// `name:` 过滤：node.name 不区分大小写子串（多值 OR'd）
    pub name_contains: Vec<String>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 10,
            kinds: Vec::new(),
            languages: Vec::new(),
            path_contains: Vec::new(),
            name_contains: Vec::new(),
        }
    }
}

/// 生成稳定的节点 ID（file_path + qualified_name 的 SHA256 截断为 16 字节十六进制）
pub fn generate_node_id(file_path: &str, qualified_name: &str) -> String {
    use sha2::{Sha256, Digest};
    let mut hasher = Sha256::new();
    hasher.update(file_path.as_bytes());
    hasher.update(b"::");
    hasher.update(qualified_name.as_bytes());
    let hash = hasher.finalize();
    hash[..16].iter().map(|b| format!("{:02x}", b)).collect()
}

// ── 图遍历相关类型 ──

/// 节点 + 边的配对（用于 callers/callees/find_usages 等返回值）
#[derive(Debug, Clone)]
pub struct NodeEdgePair {
    pub node: Node,
    pub edge: Edge,
}

/// 节点的完整上下文（getContext 返回值）
#[derive(Debug, Clone)]
pub struct Context {
    pub focal: Node,
    pub ancestors: Vec<Node>,
    pub children: Vec<Node>,
    pub incoming_refs: Vec<NodeEdgePair>,
    pub outgoing_refs: Vec<NodeEdgePair>,
    pub types: Vec<Node>,
    pub imports: Vec<Node>,
}

/// 节点复杂度指标
#[derive(Debug, Clone)]
pub struct NodeMetrics {
    pub incoming_edge_count: usize,
    pub outgoing_edge_count: usize,
    pub call_count: usize,
    pub caller_count: usize,
    pub child_count: usize,
    pub depth: usize,
}

// ── 上下文构建相关类型 ──

/// 代码块（带源代码片段的节点引用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeBlock {
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub language: String,
    pub content: String,
    pub node: Option<Node>,
}

/// 上下文统计信息
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextStats {
    pub node_count: usize,
    pub edge_count: usize,
    pub file_count: usize,
    pub code_block_count: usize,
    pub total_code_size: usize,
}

/// 任务上下文：构建好的代码上下文
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskContext {
    pub query: String,
    pub subgraph: Subgraph,
    pub entry_points: Vec<Node>,
    pub code_blocks: Vec<CodeBlock>,
    pub related_files: Vec<String>,
    pub summary: String,
    pub stats: ContextStats,
}

/// 上下文构建选项
#[derive(Debug, Clone)]
pub struct BuildContextOptions {
    pub max_nodes: usize,
    pub max_code_blocks: usize,
    pub max_code_block_size: usize,
    pub include_code: bool,
    pub format: ContextFormat,
    pub search_limit: usize,
    pub traversal_depth: usize,
    pub min_score: f64,
}

impl Default for BuildContextOptions {
    fn default() -> Self {
        Self {
            max_nodes: 20,
            max_code_blocks: 5,
            max_code_block_size: 1500,
            include_code: true,
            format: ContextFormat::Markdown,
            search_limit: 3,
            traversal_depth: 1,
            min_score: 0.3,
        }
    }
}

/// 上下文输出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFormat {
    Markdown,
    Json,
    Raw,
}

/// 查找相关上下文的选项
#[derive(Debug, Clone)]
pub struct FindRelevantContextOptions {
    pub search_limit: usize,
    pub traversal_depth: usize,
    pub max_nodes: usize,
    pub min_score: f64,
    pub edge_kinds: Vec<EdgeKind>,
    pub node_kinds: Vec<NodeKind>,
}

impl Default for FindRelevantContextOptions {
    fn default() -> Self {
        Self {
            search_limit: 3,
            traversal_depth: 1,
            max_nodes: 20,
            min_score: 0.3,
            edge_kinds: Vec::new(),
            node_kinds: HIGH_VALUE_NODE_KINDS.to_vec(),
        }
    }
}

/// 高信息价值节点类型（用于过滤低价值节点如 import/export）
pub const HIGH_VALUE_NODE_KINDS: &[NodeKind] = &[
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Class,
    NodeKind::Interface,
    NodeKind::TypeAlias,
    NodeKind::Struct,
    NodeKind::Trait,
    NodeKind::Component,
    NodeKind::Route,
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Enum,
    NodeKind::Module,
    NodeKind::Namespace,
];
