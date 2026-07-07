//! 引用解析器实现
//!
//! 对应 codegraph 的 src/resolution/index.ts 中的 `ReferenceResolver` 类
//!
//! 简化版实现，保留核心策略：
//! - 限定名精确匹配（最高置信度）
//! - 方法调用模式匹配（Type::method / Type.method）
//! - 精确名称匹配（排除 Import 节点）
//! - 内置/标准库符号过滤

use std::collections::HashSet;

use crate::db::queries::QueryBuilder;
use crate::error::CodeGraphResult;
use crate::types::*;

/// 解析统计
#[derive(Debug, Clone, Default)]
pub struct ResolutionStats {
    pub total: usize,
    pub resolved: usize,
    pub unresolved: usize,
    pub edges_created: usize,
}

/// 解析后的引用（内部结构，记录目标节点和解析策略）
struct ResolvedRef {
    target_node_id: String,
    target_kind: NodeKind,
    confidence: f64,
    resolved_by: &'static str,
}

/// 引用解析器
///
/// 持有 `QueryBuilder` 引用，提供 `resolve_all()` 方法批量解析
/// 数据库中的所有未解析引用并创建对应的边。
pub struct ReferenceResolver<'a> {
    queries: &'a QueryBuilder<'a>,
    known_names: Option<HashSet<String>>,
}

impl<'a> ReferenceResolver<'a> {
    /// 创建新的引用解析器
    pub fn new(queries: &'a QueryBuilder<'a>) -> Self {
        Self {
            queries,
            known_names: None,
        }
    }

    /// 解析所有未解析引用并创建边
    ///
    /// 流程：
    /// 1. 预加载已知符号名称集合（用于快速预过滤）
    /// 2. 读取所有未解析引用
    /// 3. 逐个尝试解析（限定名 → 方法调用模式 → 精确名称）
    /// 4. 批量插入解析出的边
    /// 5. 删除已解析的引用记录
    pub fn resolve_all(&mut self) -> CodeGraphResult<ResolutionStats> {
        let mut stats = ResolutionStats::default();

        // 预加载已知符号名称（用于 is_builtin 过滤）
        self.warm_known_names();

        let refs = self.queries.get_all_unresolved_references()?;
        stats.total = refs.len();

        if refs.is_empty() {
            return Ok(stats);
        }

        let mut resolved_edges: Vec<Edge> = Vec::new();
        let mut resolved_keys: Vec<(String, String, String)> = Vec::new();

        for r in &refs {
            // 过滤内置/标准库符号
            if self.is_builtin_or_external(&r.reference_name, r.language) {
                stats.unresolved += 1;
                continue;
            }

            // 预过滤：名称在已知符号集合中不存在且不是限定名
            if !self.has_possible_match(&r.reference_name) {
                stats.unresolved += 1;
                continue;
            }

            if let Some(resolved) = self.resolve_one(r) {
                let edge = self.create_edge(r, &resolved);
                resolved_edges.push(edge);
                resolved_keys.push((
                    r.from_node_id.clone(),
                    r.reference_name.clone(),
                    r.reference_kind.clone(),
                ));
                stats.resolved += 1;
            } else {
                stats.unresolved += 1;
            }
        }

        // 批量插入边
        if !resolved_edges.is_empty() {
            self.queries.insert_edges_batch(&resolved_edges)?;
            stats.edges_created = resolved_edges.len();
        }

        // 清理已解析的引用
        if !resolved_keys.is_empty() {
            self.queries.delete_resolved_references(&resolved_keys)?;
        }

        Ok(stats)
    }

    /// 预加载已知符号名称集合
    fn warm_known_names(&mut self) {
        if self.known_names.is_some() {
            return;
        }
        match self.queries.get_all_node_names() {
            Ok(names) => {
                self.known_names = Some(names.into_iter().collect());
            }
            Err(_) => {
                self.known_names = Some(HashSet::new());
            }
        }
    }

    /// 检查名称是否有可能匹配的符号
    ///
    /// 对于限定名（含 `::` 或 `.`），检查各部分；
    /// 对于简单名，直接检查是否存在于已知名称集合。
    fn has_possible_match(&self, name: &str) -> bool {
        let known = match &self.known_names {
            Some(k) => k,
            None => return true,
        };

        if known.contains(name) {
            return true;
        }

        // 限定名：检查各部分
        if let Some(idx) = name.find("::") {
            let receiver = &name[..idx];
            let member = &name[idx + 2..];
            if known.contains(receiver) || known.contains(member) {
                return true;
            }
            // 多段限定名 a::b::c → 检查最后一段
            if let Some(last) = name.rfind("::") {
                let tail = &name[last + 2..];
                if !tail.is_empty() && known.contains(tail) {
                    return true;
                }
            }
        } else if let Some(idx) = name.find('.') {
            let receiver = &name[..idx];
            let member = &name[idx + 1..];
            if known.contains(receiver) || known.contains(member) {
                return true;
            }
            // JVM FQN: com.example.foo.Bar → 检查最后一段
            if let Some(last) = name.rfind('.') {
                let tail = &name[last + 1..];
                if !tail.is_empty() && known.contains(tail) {
                    return true;
                }
            }
        }

        false
    }

    /// 解析单个引用
    ///
    /// 按优先级尝试各策略：
    /// 1. 限定名精确匹配（reference_name 含 `::` 或 `.`）
    /// 2. 方法调用模式（Type::method / Type.method → 查 qualified_name）
    /// 3. 精确名称匹配（排除 Import 节点）
    fn resolve_one(&self, r: &UnresolvedReference) -> Option<ResolvedRef> {
        // 策略 1：限定名精确匹配
        if r.reference_name.contains("::") || r.reference_name.contains('.') {
            if let Some(resolved) = self.match_by_qualified_name(r) {
                return Some(resolved);
            }
        }

        // 策略 2：方法调用模式
        if let Some(resolved) = self.match_method_call(r) {
            return Some(resolved);
        }

        // 策略 3：精确名称匹配
        if let Some(resolved) = self.match_by_exact_name(r) {
            return Some(resolved);
        }

        None
    }

    /// 策略 1：限定名精确匹配
    ///
    /// 当 `reference_name` 形如 `Type::method` 或 `Type.method` 时，
    /// 直接与节点的 `qualified_name` 精确比较。
    fn match_by_qualified_name(&self, r: &UnresolvedReference) -> Option<ResolvedRef> {
        let candidates = self
            .queries
            .get_nodes_by_qualified_name_exact(&r.reference_name)
            .ok()?;

        if candidates.is_empty() {
            // 尝试将 `.` 替换为 `::`（Type.method → Type::method）
            if r.reference_name.contains('.') && !r.reference_name.contains("::") {
                let scoped = r.reference_name.replace('.', "::");
                let scoped_candidates = self
                    .queries
                    .get_nodes_by_qualified_name_exact(&scoped)
                    .ok()?;
                if let Some(node) = self.pick_best_candidate(scoped_candidates, r) {
                    return Some(node);
                }
            }
            return None;
        }

        self.pick_best_candidate(candidates, r)
    }

    /// 策略 2：方法调用模式匹配
    ///
    /// 对于 `Type.method` 或 `Type::method` 形式的引用，
    /// 构造 `Type::method` 限定名查找方法节点。
    fn match_method_call(&self, r: &UnresolvedReference) -> Option<ResolvedRef> {
        let (type_name, method_name) = split_method_call(&r.reference_name)?;

        // 构造 Type::method 限定名
        let qualified = format!("{}::{}", type_name, method_name);
        let candidates = self
            .queries
            .get_nodes_by_qualified_name_exact(&qualified)
            .ok()?;

        if candidates.is_empty() {
            return None;
        }

        // 只接受方法/函数类型
        let method_candidates: Vec<_> = candidates
            .into_iter()
            .filter(|n| matches!(n.kind, NodeKind::Method | NodeKind::Function))
            .collect();

        if method_candidates.is_empty() {
            return None;
        }

        self.pick_best_candidate(method_candidates, r)
    }

    /// 策略 3：精确名称匹配
    ///
    /// `reference_name` 与节点 `name` 精确比较，排除 Import 节点。
    fn match_by_exact_name(&self, r: &UnresolvedReference) -> Option<ResolvedRef> {
        let candidates = self.queries.get_nodes_by_name(&r.reference_name).ok()?;

        // 排除 Import 节点（导入语句不是定义）
        let candidates: Vec<_> = candidates
            .into_iter()
            .filter(|n| n.kind != NodeKind::Import)
            .collect();

        if candidates.is_empty() {
            return None;
        }

        self.pick_best_candidate(candidates, r)
    }

    /// 从候选节点中选取最佳匹配
    ///
    /// 优先级：
    /// 1. 同语言 + 同文件
    /// 2. 同语言
    /// 3. 唯一候选
    fn pick_best_candidate(
        &self,
        candidates: Vec<Node>,
        r: &UnresolvedReference,
    ) -> Option<ResolvedRef> {
        if candidates.is_empty() {
            return None;
        }

        if candidates.len() == 1 {
            let n = &candidates[0];
            return Some(ResolvedRef {
                target_node_id: n.id.clone(),
                target_kind: n.kind,
                confidence: 0.9,
                resolved_by: "exact-match",
            });
        }

        // 多候选：优先同语言 + 同文件
        let same_lang_same_file: Vec<_> = candidates
            .iter()
            .filter(|n| n.language == r.language && n.file_path == r.file_path)
            .collect();

        if same_lang_same_file.len() == 1 {
            let n = same_lang_same_file[0];
            return Some(ResolvedRef {
                target_node_id: n.id.clone(),
                target_kind: n.kind,
                confidence: 0.95,
                resolved_by: "qualified-name",
            });
        }

        // 其次同语言
        let same_lang: Vec<_> = candidates
            .iter()
            .filter(|n| n.language == r.language)
            .collect();

        if same_lang.len() == 1 {
            let n = same_lang[0];
            return Some(ResolvedRef {
                target_node_id: n.id.clone(),
                target_kind: n.kind,
                confidence: 0.85,
                resolved_by: "exact-match",
            });
        }

        // 同语言多候选：取第一个（按 file_path, start_line 排序）
        if let Some(n) = same_lang.first() {
            return Some(ResolvedRef {
                target_node_id: n.id.clone(),
                target_kind: n.kind,
                confidence: 0.5,
                resolved_by: "exact-match",
            });
        }

        // 跨语言：取第一个，降低置信度
        let n = &candidates[0];
        Some(ResolvedRef {
            target_node_id: n.id.clone(),
            target_kind: n.kind,
            confidence: 0.4,
            resolved_by: "exact-match",
        })
    }

    /// 从解析结果创建边
    ///
    /// 边类型映射 + 提升：
    /// - `extends` → `implements`（当目标是 interface/trait/protocol）
    /// - `calls` → `instantiates`（当目标是 class/struct）
    /// - `function_ref` → `references`
    fn create_edge(&self, r: &UnresolvedReference, resolved: &ResolvedRef) -> Edge {
        let mut kind = match r.reference_kind.as_str() {
            "calls" => EdgeKind::Calls,
            "references" => EdgeKind::References,
            "imports" => EdgeKind::Imports,
            "extends" => EdgeKind::Extends,
            "implements" => EdgeKind::Implements,
            "function_ref" => EdgeKind::References,
            _ => EdgeKind::References,
        };

        // extends → implements（目标为接口/trait/协议）
        if kind == EdgeKind::Extends
            && matches!(
                resolved.target_kind,
                NodeKind::Interface | NodeKind::Trait | NodeKind::Protocol
            )
        {
            kind = EdgeKind::Implements;
        }

        // calls → instantiates（目标为 class/struct）
        if kind == EdgeKind::Calls
            && matches!(resolved.target_kind, NodeKind::Class | NodeKind::Struct)
        {
            kind = EdgeKind::Instantiates;
        }

        Edge {
            source: r.from_node_id.clone(),
            target: resolved.target_node_id.clone(),
            kind,
            metadata: Some(serde_json::json!({
                "confidence": resolved.confidence,
                "resolvedBy": resolved.resolved_by,
            })),
            line: Some(r.line),
            column: Some(r.column),
            provenance: Some(EdgeProvenance::Heuristic),
        }
    }

    /// 检查引用是否为内置/标准库符号
    ///
    /// 过滤常见标准库函数，避免创建无意义的边。
    fn is_builtin_or_external(&self, name: &str, language: Language) -> bool {
        match language {
            Language::Rust => is_rust_builtin(name),
            Language::Python => is_python_builtin(name),
            Language::JavaScript | Language::Jsx => is_js_builtin(name),
            Language::TypeScript | Language::Tsx => is_js_builtin(name),
            Language::Go => is_go_builtin(name),
            _ => false,
        }
    }
}

/// 拆分方法调用引用名
///
/// `Type::method` → (`Type`, `method`)
/// `Type.method` → (`Type`, `method`)
/// `a.b.c` → (`a.b`, `c`)（取最后一个 `.` 后的部分为方法名）
/// `a::b::c` → (`a::b`, `c`)
fn split_method_call(name: &str) -> Option<(String, String)> {
    // 优先按 `::` 拆分
    if let Some(idx) = name.rfind("::") {
        let receiver = &name[..idx];
        let method = &name[idx + 2..];
        if !receiver.is_empty() && !method.is_empty() {
            return Some((receiver.to_string(), method.to_string()));
        }
    }

    // 按 `.` 拆分
    if let Some(idx) = name.rfind('.') {
        let receiver = &name[..idx];
        let method = &name[idx + 1..];
        if !receiver.is_empty() && !method.is_empty() {
            return Some((receiver.to_string(), method.to_string()));
        }
    }

    None
}

/// Rust 标准库/内置符号
fn is_rust_builtin(name: &str) -> bool {
    // 常见 Rust 标准库函数
    const RUST_BUILTINS: &[&str] = &[
        "println", "print", "eprintln", "eprint", "dbg", "vec", "format",
        "panic", "todo", "unimplemented", "unreachable", "assert", "assert_eq",
        "assert_ne", "debug_assert", "debug_assert_eq", "debug_assert_ne",
        "write", "writeln", "clone", "default", "drop", "into", "from",
        "as_ref", "as_mut", "into_iter", "iter", "iter_mut",
        "len", "is_empty", "push", "pop", "insert", "remove", "contains",
        "get", "set", "new", "with_capacity", "capacity",
        "Some", "None", "Ok", "Err", "Result", "Option",
        "Box", "Vec", "String", "str", "Rc", "Arc", "Cell", "RefCell",
        "HashMap", "HashSet", "BTreeMap", "BTreeSet",
    ];
    RUST_BUILTINS.contains(&name)
}

/// Python 内置符号
fn is_python_builtin(name: &str) -> bool {
    const PYTHON_BUILTINS: &[&str] = &[
        "print", "len", "range", "str", "int", "float", "list", "dict", "set",
        "tuple", "open", "input", "type", "isinstance", "hasattr", "getattr",
        "setattr", "super", "self", "cls", "None", "True", "False",
        "append", "extend", "insert", "remove", "pop", "clear", "sort",
        "reverse", "copy", "update", "keys", "values", "items", "get",
    ];
    PYTHON_BUILTINS.contains(&name)
}

/// JavaScript/TypeScript 内置符号
fn is_js_builtin(name: &str) -> bool {
    const JS_BUILTINS: &[&str] = &[
        "console", "window", "document", "global", "process",
        "Promise", "Array", "Object", "String", "Number", "Boolean",
        "Date", "Math", "JSON", "RegExp", "Error", "Map", "Set",
        "setTimeout", "setInterval", "clearTimeout", "clearInterval",
        "fetch", "require", "module", "exports",
        "useState", "useEffect", "useContext", "useReducer", "useCallback",
        "useMemo", "useRef",
    ];
    JS_BUILTINS.contains(&name)
}

/// Go 内置符号
fn is_go_builtin(name: &str) -> bool {
    const GO_BUILTINS: &[&str] = &[
        "make", "new", "len", "cap", "append", "copy", "delete", "close",
        "panic", "recover", "print", "println",
        "int", "int8", "int16", "int32", "int64",
        "uint", "uint8", "uint16", "uint32", "uint64",
        "float32", "float64", "string", "bool", "byte", "rune", "any",
        "error", "nil", "true", "false",
    ];
    // fmt.Println 等 stdlib 调用
    if let Some(idx) = name.find('.') {
        let pkg = &name[..idx];
        const GO_STDLIB: &[&str] = &[
            "fmt", "os", "io", "net", "http", "log", "math", "sort", "sync",
            "time", "path", "bytes", "strings", "strconv", "errors", "context",
        ];
        if GO_STDLIB.contains(&pkg) {
            return true;
        }
    }
    GO_BUILTINS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DatabaseConnection;
    use tempfile::TempDir;

    fn setup_db() -> (TempDir, DatabaseConnection) {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        (tmp, db)
    }

    #[test]
    fn test_split_method_call_scoped() {
        let (t, m) = split_method_call("Type::method").unwrap();
        assert_eq!(t, "Type");
        assert_eq!(m, "method");
    }

    #[test]
    fn test_split_method_call_dotted() {
        let (t, m) = split_method_call("Type.method").unwrap();
        assert_eq!(t, "Type");
        assert_eq!(m, "method");
    }

    #[test]
    fn test_split_method_call_multi_scoped() {
        let (t, m) = split_method_call("a::b::c").unwrap();
        assert_eq!(t, "a::b");
        assert_eq!(m, "c");
    }

    #[test]
    fn test_split_method_call_multi_dotted() {
        let (t, m) = split_method_call("a.b.c").unwrap();
        assert_eq!(t, "a.b");
        assert_eq!(m, "c");
    }

    #[test]
    fn test_split_method_call_no_separator() {
        assert!(split_method_call("simple_name").is_none());
    }

    #[test]
    fn test_resolve_empty_db() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());
        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.total, 0);
        assert_eq!(stats.resolved, 0);
    }

    #[test]
    fn test_resolve_calls_edge() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());

        // 创建两个函数节点
        let caller = Node {
            id: "file:lib.rs::caller".into(),
            kind: NodeKind::Function,
            name: "caller".into(),
            qualified_name: "caller".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            start_line: 1,
            end_line: 1,
            ..Default::default()
        };
        let callee = Node {
            id: "file:lib.rs::callee".into(),
            kind: NodeKind::Function,
            name: "callee".into(),
            qualified_name: "callee".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            start_line: 2,
            end_line: 2,
            ..Default::default()
        };
        q.insert_nodes_batch(&[caller.clone(), callee.clone()]).unwrap();

        // 创建未解析引用：caller calls callee
        let r = UnresolvedReference {
            from_node_id: caller.id.clone(),
            reference_name: "callee".into(),
            reference_kind: "calls".into(),
            line: 1,
            column: 0,
            candidates: Vec::new(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
        };
        q.insert_unresolved_references_batch(&[r]).unwrap();

        // 解析
        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.total, 1);
        assert_eq!(stats.resolved, 1);
        assert_eq!(stats.edges_created, 1);

        // 验证边已创建
        let outgoing = q.get_outgoing_edges(&caller.id, None).unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].kind, EdgeKind::Calls);
        assert_eq!(outgoing[0].target, callee.id);

        // 验证已解析引用已删除
        assert_eq!(q.get_unresolved_references_count().unwrap(), 0);
    }

    #[test]
    fn test_resolve_method_call_pattern() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());

        // 创建 struct 和 method
        let struct_node = Node {
            id: "file:lib.rs::Calculator".into(),
            kind: NodeKind::Struct,
            name: "Calculator".into(),
            qualified_name: "Calculator".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            ..Default::default()
        };
        let method_node = Node {
            id: "file:lib.rs::Calculator::add".into(),
            kind: NodeKind::Method,
            name: "add".into(),
            qualified_name: "Calculator::add".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            ..Default::default()
        };
        let caller = Node {
            id: "file:lib.rs::main".into(),
            kind: NodeKind::Function,
            name: "main".into(),
            qualified_name: "main".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            ..Default::default()
        };
        q.insert_nodes_batch(&[struct_node, method_node, caller.clone()])
            .unwrap();

        // 创建未解析引用：caller calls Calculator::add
        let r = UnresolvedReference {
            from_node_id: caller.id.clone(),
            reference_name: "Calculator::add".into(),
            reference_kind: "calls".into(),
            line: 5,
            column: 0,
            candidates: Vec::new(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
        };
        q.insert_unresolved_references_batch(&[r]).unwrap();

        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.resolved, 1);

        let outgoing = q.get_outgoing_edges(&caller.id, None).unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].kind, EdgeKind::Calls);
    }

    #[test]
    fn test_resolve_filters_builtins() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());

        let caller = Node {
            id: "file:lib.rs::main".into(),
            kind: NodeKind::Function,
            name: "main".into(),
            qualified_name: "main".into(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
            ..Default::default()
        };
        q.insert_nodes_batch(std::slice::from_ref(&caller)).unwrap();

        // println 是内置函数，应被过滤
        let r = UnresolvedReference {
            from_node_id: caller.id.clone(),
            reference_name: "println".into(),
            reference_kind: "calls".into(),
            line: 1,
            column: 0,
            candidates: Vec::new(),
            file_path: "lib.rs".into(),
            language: Language::Rust,
        };
        q.insert_unresolved_references_batch(&[r]).unwrap();

        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.total, 1);
        assert_eq!(stats.resolved, 0);
        assert_eq!(stats.edges_created, 0);
    }

    #[test]
    fn test_resolve_extends_to_implements() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());

        let class_node = Node {
            id: "file:lib.rs::Dog".into(),
            kind: NodeKind::Class,
            name: "Dog".into(),
            qualified_name: "Dog".into(),
            file_path: "lib.rs".into(),
            language: Language::Python,
            ..Default::default()
        };
        let interface_node = Node {
            id: "file:lib.rs::Animal".into(),
            kind: NodeKind::Interface,
            name: "Animal".into(),
            qualified_name: "Animal".into(),
            file_path: "lib.rs".into(),
            language: Language::Python,
            ..Default::default()
        };
        q.insert_nodes_batch(&[class_node.clone(), interface_node])
            .unwrap();

        let r = UnresolvedReference {
            from_node_id: class_node.id.clone(),
            reference_name: "Animal".into(),
            reference_kind: "extends".into(),
            line: 1,
            column: 0,
            candidates: Vec::new(),
            file_path: "lib.rs".into(),
            language: Language::Python,
        };
        q.insert_unresolved_references_batch(&[r]).unwrap();

        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.resolved, 1);

        // extends 应被提升为 implements（目标是 interface）
        let outgoing = q.get_outgoing_edges(&class_node.id, None).unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].kind, EdgeKind::Implements);
    }

    #[test]
    fn test_resolve_calls_to_instantiates() {
        let (_tmp, db) = setup_db();
        let q = QueryBuilder::new(db.connection());

        let caller = Node {
            id: "file:lib.rs::main".into(),
            kind: NodeKind::Function,
            name: "main".into(),
            qualified_name: "main".into(),
            file_path: "lib.rs".into(),
            language: Language::Python,
            ..Default::default()
        };
        let class_node = Node {
            id: "file:lib.rs::Dog".into(),
            kind: NodeKind::Class,
            name: "Dog".into(),
            qualified_name: "Dog".into(),
            file_path: "lib.rs".into(),
            language: Language::Python,
            ..Default::default()
        };
        q.insert_nodes_batch(&[caller.clone(), class_node]).unwrap();

        let r = UnresolvedReference {
            from_node_id: caller.id.clone(),
            reference_name: "Dog".into(),
            reference_kind: "calls".into(),
            line: 1,
            column: 0,
            candidates: Vec::new(),
            file_path: "lib.rs".into(),
            language: Language::Python,
        };
        q.insert_unresolved_references_batch(&[r]).unwrap();

        let mut resolver = ReferenceResolver::new(&q);
        let stats = resolver.resolve_all().unwrap();
        assert_eq!(stats.resolved, 1);

        // calls 应被提升为 instantiates（目标是 class）
        let outgoing = q.get_outgoing_edges(&caller.id, None).unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].kind, EdgeKind::Instantiates);
    }
}
