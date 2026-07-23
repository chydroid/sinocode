//! 上下文构建器
//!
//! 对应 codegraph 的 src/context/index.ts
//!
//! 结合 FTS5 全文搜索、图遍历与代码块提取，构建丰富的任务上下文。
//! 输出结构化的 [`TaskContext`]，可格式化为 Markdown / JSON 注入到 LLM。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::db::queries::QueryBuilder;
use crate::error::CodeGraphResult;
use crate::graph::traversal::GraphTraverser;

static CAMEL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z][a-z]+(?:[A-Z][a-z]*)*|[a-z]+(?:[A-Z][a-z]*)+)\b").unwrap()
});
static SNAKE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([a-z][a-z0-9]*(?:_[a-z0-9]+)+)\b").unwrap()
});
static SCREAMING_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+)\b").unwrap()
});
static ACRONYM_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([A-Z]{2,})\b").unwrap());
static DOT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([a-zA-Z][a-zA-Z0-9]*(?:\.[a-zA-Z][a-zA-Z0-9]*)+)\b").unwrap()
});
static LOWERCASE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([a-z][a-z0-9]{2,})\b").unwrap());
use crate::types::*;

use super::formatter::{format_context_as_json, format_context_as_markdown};

/// 从自然语言查询中提取可能的符号名
///
/// 识别以下模式：
/// - CamelCase：`UserService`、`signInWithGoogle`
/// - snake_case：`user_service`、`sign_in`
/// - SCREAMING_SNAKE：`MAX_RETRIES`
/// - 全大写缩写：`REST`、`HTTP`、`API`
/// - 点分记法：`app.isPackaged`（拆分各部分）
/// - 纯小写标识符：`undo`、`render`、`parse`
///
/// 过滤常见英语单词，避免匹配数千个无关代码符号。
pub fn extract_symbols_from_query(query: &str) -> Vec<String> {
    let mut symbols: HashSet<String> = HashSet::new();

    for cap in CAMEL_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            if m.as_str().len() >= 2 {
                symbols.insert(m.as_str().to_string());
            }
        }
    }

    for cap in SNAKE_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            if m.as_str().len() >= 3 {
                symbols.insert(m.as_str().to_string());
            }
        }
    }

    for cap in SCREAMING_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            symbols.insert(m.as_str().to_string());
        }
    }

    for cap in ACRONYM_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            symbols.insert(m.as_str().to_string());
        }
    }

    for cap in DOT_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            symbols.insert(m.as_str().to_string());
            for part in m.as_str().split('.') {
                if part.len() >= 2 {
                    symbols.insert(part.to_string());
                }
            }
        }
    }

    for cap in LOWERCASE_REGEX.captures_iter(query) {
        if let Some(m) = cap.get(1) {
            symbols.insert(m.as_str().to_string());
        }
    }

    symbols
        .into_iter()
        .filter(|s| !is_common_english_word(s))
        .collect()
}

/// 判断字符串是否为常见英语单词（不应作为符号名搜索）
fn is_common_english_word(s: &str) -> bool {
    let lower = s.to_lowercase();
    matches!(
        lower.as_str(),
        "the" | "and" | "for" | "with" | "from" | "this" | "that" | "have" | "been"
            | "will" | "would" | "could" | "should" | "does" | "done" | "make" | "made"
            | "use" | "used" | "using" | "work" | "works" | "find" | "found" | "show"
            | "call" | "called" | "calling" | "get" | "set" | "add" | "all" | "any"
            | "how" | "what" | "when" | "where" | "which" | "who" | "why"
            | "not" | "but" | "are" | "was" | "were" | "has" | "had" | "its"
            | "can" | "did" | "may" | "also" | "into" | "than" | "then" | "them"
            | "each" | "other" | "some" | "such" | "only" | "same" | "about"
            | "after" | "before" | "between" | "through" | "during" | "without"
            | "again" | "further" | "once" | "here" | "there" | "both" | "just"
            | "more" | "most" | "very" | "being" | "having" | "doing"
            | "system" | "need" | "needs" | "want" | "wants" | "like" | "look"
            | "change" | "changes" | "changed" | "changing"
            | "layer" | "handle" | "handles" | "handling" | "incoming" | "outgoing"
            | "data" | "flow" | "flows" | "level" | "levels" | "request" | "requests"
            | "response" | "responses" | "implement" | "implements" | "implementation"
            | "interface" | "interfaces" | "class" | "classes" | "method" | "methods"
            | "trigger" | "triggers" | "affected" | "affect" | "affects"
            | "else" | "code" | "failing" | "failed" | "silently" | "decide" | "decides"
            | "return" | "returns" | "returned" | "take" | "takes" | "taken"
            | "check" | "checks" | "checked" | "create" | "creates" | "created"
            | "read" | "reads" | "write" | "writes" | "written"
            | "start" | "starts" | "stop" | "stops" | "run" | "runs" | "running"
    )
}

/// 上下文构建器
///
/// 协调语义搜索与图遍历，为任务构建综合上下文。
pub struct ContextBuilder<'a> {
    project_root: String,
    queries: &'a QueryBuilder<'a>,
    traverser: &'a GraphTraverser<'a>,
}

impl<'a> ContextBuilder<'a> {
    /// 创建新的上下文构建器
    pub fn new(
        project_root: impl Into<String>,
        queries: &'a QueryBuilder<'a>,
        traverser: &'a GraphTraverser<'a>,
    ) -> Self {
        Self {
            project_root: project_root.into(),
            queries,
            traverser,
        }
    }

    /// 为任务构建上下文
    ///
    /// 流水线：
    /// 1. 解析任务输入（字符串或 {title, description}）
    /// 2. 运行语义搜索找到入口点
    /// 3. 围绕入口点扩展图
    /// 4. 为关键节点提取代码块
    /// 5. 格式化输出
    pub fn build_context(
        &self,
        query: &str,
        options: &BuildContextOptions,
    ) -> CodeGraphResult<TaskContext> {
        // 查找相关上下文（语义搜索 + 图扩展）
        let subgraph = self.find_relevant_context(
            query,
            &FindRelevantContextOptions {
                search_limit: options.search_limit,
                traversal_depth: options.traversal_depth,
                max_nodes: options.max_nodes,
                min_score: options.min_score,
                edge_kinds: Vec::new(),
                node_kinds: HIGH_VALUE_NODE_KINDS.to_vec(),
            },
        )?;

        // 入口点（来自语义搜索）
        let entry_points = self.get_entry_points(&subgraph);

        // 提取代码块
        let code_blocks = if options.include_code {
            self.extract_code_blocks(&subgraph, options.max_code_blocks, options.max_code_block_size)?
        } else {
            Vec::new()
        };

        // 相关文件
        let related_files = self.get_related_files(&subgraph);

        // 摘要
        let summary = self.generate_summary(query, &subgraph, &entry_points);

        // 统计
        let stats = ContextStats {
            node_count: subgraph.nodes.len(),
            edge_count: subgraph.edges.len(),
            file_count: related_files.len(),
            code_block_count: code_blocks.len(),
            total_code_size: code_blocks.iter().map(|b| b.content.len()).sum(),
        };

        Ok(TaskContext {
            query: query.to_string(),
            subgraph,
            entry_points,
            code_blocks,
            related_files,
            summary,
            stats,
        })
    }

    /// 构建上下文并按指定格式输出
    pub fn build_context_formatted(
        &self,
        query: &str,
        options: &BuildContextOptions,
    ) -> CodeGraphResult<String> {
        let context = self.build_context(query, options)?;
        let output = match options.format {
            ContextFormat::Markdown => format_context_as_markdown(&context),
            ContextFormat::Json => format_context_as_json(&context),
            ContextFormat::Raw => format!("{:?}", context),
        };
        Ok(output)
    }

    /// 探索符号：通过精确名称查找节点并构建上下文
    ///
    /// 用于 `codegraph_explore` 工具：用户提供具体符号名，
    /// 返回该符号的代码块 + 相关调用者/被调用者。
    pub fn explore(&self, symbol_name: &str, max_nodes: usize) -> CodeGraphResult<TaskContext> {
        // 精确名称查找
        let exact = self.queries.get_nodes_by_name(symbol_name)?;
        let mut entry_ids: Vec<String> = exact.iter().map(|n| n.id.clone()).collect();

        // 如果没找到，尝试从符号名中提取关键字再搜索
        if entry_ids.is_empty() {
            let symbols = extract_symbols_from_query(symbol_name);
            for sym in symbols.iter().take(3) {
                let found = self.queries.get_nodes_by_name(sym)?;
                entry_ids.extend(found.iter().map(|n| n.id.clone()));
                if entry_ids.len() >= max_nodes {
                    break;
                }
            }
        }

        // 如果还是没找到，使用 FTS 搜索
        if entry_ids.is_empty() {
            let results = self.queries.search_nodes(
                symbol_name,
                &SearchOptions {
                    limit: 3,
                    ..Default::default()
                },
            )?;
            entry_ids.extend(results.iter().map(|r| r.node.id.clone()));
        }

        // 围绕入口点构建子图
        let mut subgraph = Subgraph::default();
        for id in &entry_ids {
            if let Some(node) = self.queries.get_node_by_id(id)? {
                subgraph.nodes.insert(node.id.clone(), node.clone());
                subgraph.roots.push(node.id.clone());

                // 扩展一跳：调用者 + 被调用者
                let callers = self.traverser.get_callers(id, 1)?;
                let callees = self.traverser.get_callees(id, 1)?;

                for pair in callers.iter().take(5) {
                    subgraph.nodes.insert(pair.node.id.clone(), pair.node.clone());
                    subgraph.edges.push(pair.edge.clone());
                }
                for pair in callees.iter().take(5) {
                    subgraph.nodes.insert(pair.node.id.clone(), pair.node.clone());
                    subgraph.edges.push(pair.edge.clone());
                }

                if subgraph.nodes.len() >= max_nodes {
                    break;
                }
            }
        }

        let entry_points: Vec<Node> = entry_ids
            .iter()
            .filter_map(|id| subgraph.nodes.get(id).cloned())
            .collect();

        let code_blocks = self.extract_code_blocks(&subgraph, 3, 1500)?;
        let related_files = self.get_related_files(&subgraph);
        let summary = format!("Explored symbol: {}", symbol_name);
        let stats = ContextStats {
            node_count: subgraph.nodes.len(),
            edge_count: subgraph.edges.len(),
            file_count: related_files.len(),
            code_block_count: code_blocks.len(),
            total_code_size: code_blocks.iter().map(|b| b.content.len()).sum(),
        };

        Ok(TaskContext {
            query: symbol_name.to_string(),
            subgraph,
            entry_points,
            code_blocks,
            related_files,
            summary,
            stats,
        })
    }

    /// 查找相关上下文：混合搜索（精确符号 + FTS 语义搜索 + 图扩展）
    pub fn find_relevant_context(
        &self,
        query: &str,
        options: &FindRelevantContextOptions,
    ) -> CodeGraphResult<Subgraph> {
        let mut subgraph = Subgraph::default();
        let mut candidate_ids: Vec<String> = Vec::new();
        let mut scored: Vec<(Node, f64)> = Vec::new();

        // 1. 精确符号查找（从查询中提取符号名）
        let symbols = extract_symbols_from_query(query);
        for sym in symbols.iter().take(5) {
            let found = self.queries.get_nodes_by_name(sym)?;
            for node in found {
                // 精确匹配得分 1.0
                scored.push((node, 1.0));
            }
        }

        // 2. FTS5 语义搜索
        let fts_results = self.queries.search_nodes(
            query,
            &SearchOptions {
                limit: options.search_limit * 2,
                kinds: options.node_kinds.clone(),
                ..Default::default()
            },
        )?;
        for result in fts_results {
            if result.score >= options.min_score {
                scored.push((result.node, result.score));
            }
        }

        // 去重：保留每个 id 的最高分
        let mut best: HashMap<String, (Node, f64)> = HashMap::new();
        for (node, score) in scored {
            best.entry(node.id.clone())
                .and_modify(|e| {
                    if score > e.1 {
                        *e = (node.clone(), score);
                    }
                })
                .or_insert((node, score));
        }

        // 按分数排序，取前 search_limit 个作为入口点
        let mut sorted: Vec<(Node, f64)> = best.into_values().collect();
        sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let entries: Vec<Node> = sorted
            .iter()
            .take(options.search_limit)
            .map(|(n, _)| n.clone())
            .collect();

        for node in &entries {
            subgraph.nodes.insert(node.id.clone(), node.clone());
            subgraph.roots.push(node.id.clone());
            candidate_ids.push(node.id.clone());
        }

        // 3. 图扩展：围绕入口点遍历
        for id in &candidate_ids {
            if subgraph.nodes.len() >= options.max_nodes {
                break;
            }
            self.expand_graph(id, &mut subgraph, options)?;
        }

        Ok(subgraph)
    }

    /// 围绕一个节点扩展子图（一跳邻居）
    fn expand_graph(
        &self,
        node_id: &str,
        subgraph: &mut Subgraph,
        options: &FindRelevantContextOptions,
    ) -> CodeGraphResult<()> {
        // 调用者
        let callers = self.traverser.get_callers(node_id, 1)?;
        for pair in callers.iter().take(3) {
            if subgraph.nodes.len() >= options.max_nodes {
                return Ok(());
            }
            if self.is_high_value(&pair.node, &options.node_kinds) {
                subgraph.nodes.insert(pair.node.id.clone(), pair.node.clone());
                subgraph.edges.push(pair.edge.clone());
            }
        }

        // 被调用者
        let callees = self.traverser.get_callees(node_id, 1)?;
        for pair in callees.iter().take(3) {
            if subgraph.nodes.len() >= options.max_nodes {
                return Ok(());
            }
            if self.is_high_value(&pair.node, &options.node_kinds) {
                subgraph.nodes.insert(pair.node.id.clone(), pair.node.clone());
                subgraph.edges.push(pair.edge.clone());
            }
        }

        // 父节点（容器）
        let ancestors = self.traverser.get_ancestors(node_id)?;
        for node in ancestors.iter().take(2) {
            if subgraph.nodes.len() >= options.max_nodes {
                return Ok(());
            }
            subgraph.nodes.insert(node.id.clone(), node.clone());
        }

        Ok(())
    }

    /// 判断节点是否为高价值类型
    fn is_high_value(&self, node: &Node, kinds: &[NodeKind]) -> bool {
        kinds.is_empty() || kinds.contains(&node.kind)
    }

    /// 获取入口点（子图的根节点）
    fn get_entry_points(&self, subgraph: &Subgraph) -> Vec<Node> {
        subgraph
            .roots
            .iter()
            .filter_map(|id| subgraph.nodes.get(id).cloned())
            .collect()
    }

    /// 提取代码块：从源文件读取节点对应的源代码片段
    fn extract_code_blocks(
        &self,
        subgraph: &Subgraph,
        max_blocks: usize,
        max_size: usize,
    ) -> CodeGraphResult<Vec<CodeBlock>> {
        let mut blocks = Vec::new();
        let mut file_cache: HashMap<String, Vec<String>> = HashMap::new();

        // 优先为入口点（根节点）提取代码块
        let mut processed: HashSet<String> = HashSet::new();
        let mut ordered_ids: Vec<String> = subgraph.roots.clone();
        ordered_ids.extend(subgraph.nodes.keys().cloned());

        for id in ordered_ids {
            if blocks.len() >= max_blocks {
                break;
            }
            if processed.contains(&id) {
                continue;
            }
            processed.insert(id.clone());

            let node = match subgraph.nodes.get(&id) {
                Some(n) => n,
                None => continue,
            };

            // 跳过低价值节点
            if matches!(node.kind, NodeKind::Import | NodeKind::Export | NodeKind::Parameter) {
                continue;
            }

            // 读取文件内容（带缓存）
            let lines = if let Some(cached) = file_cache.get(&node.file_path) {
                cached.clone()
            } else {
                let full_path = if Path::new(&node.file_path).is_absolute() {
                    node.file_path.clone()
                } else {
                    Path::new(&self.project_root)
                        .join(&node.file_path)
                        .to_string_lossy()
                        .to_string()
                };
                // R13-F9: 剥离 UTF-8 BOM，避免首行解析异常
                match std::fs::read_to_string(&full_path)
                    .map(|c| c.strip_prefix('\u{feff}').map(|s| s.to_string()).unwrap_or(c))
                {
                    Ok(content) => {
                        let lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
                        file_cache.insert(node.file_path.clone(), lines.clone());
                        lines
                    }
                    Err(_) => continue,
                }
            };

            // 提取节点对应的行范围
            let start = (node.start_line as usize).saturating_sub(1);
            let end = (node.end_line as usize).min(lines.len());
            if start >= end {
                continue;
            }
            let content: String = lines[start..end].join("\n");
            // R13-F10: 按字节安全截断（回退到 char_boundary），避免 CJK 文本超出预算
            let truncated = if content.len() > max_size {
                let mut end = max_size.saturating_sub(3);
                while end > 0 && !content.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}...", &content[..end])
            } else {
                content
            };

            blocks.push(CodeBlock {
                file_path: node.file_path.clone(),
                start_line: node.start_line,
                end_line: node.end_line,
                language: node.language.as_str().to_string(),
                content: truncated,
                node: Some(node.clone()),
            });
        }

        Ok(blocks)
    }

    /// 获取子图中涉及的所有文件路径
    fn get_related_files(&self, subgraph: &Subgraph) -> Vec<String> {
        let mut files: Vec<String> = subgraph
            .nodes
            .values()
            .map(|n| n.file_path.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        files.sort();
        files
    }

    /// 生成上下文摘要
    fn generate_summary(&self, query: &str, _subgraph: &Subgraph, entry_points: &[Node]) -> String {
        if entry_points.is_empty() {
            return format!("No relevant code found for query: {}", query);
        }
        let kinds: Vec<&str> = entry_points.iter().map(|n| n.kind.as_str()).collect();
        let files: HashSet<&str> = entry_points.iter().map(|n| n.file_path.as_str()).collect();
        format!(
            "Found {} entry point(s) across {} file(s). Top symbols: {}. Node kinds: {}.",
            entry_points.len(),
            files.len(),
            entry_points
                .iter()
                .take(3)
                .map(|n| n.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            kinds.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DatabaseConnection;
    use tempfile::TempDir;

    fn setup_empty_db() -> (TempDir, DatabaseConnection) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        (dir, db)
    }

    #[test]
    fn test_extract_symbols_camel_case() {
        let symbols = extract_symbols_from_query("How does UserService work?");
        assert!(symbols.iter().any(|s| s == "UserService"));
    }

    #[test]
    fn test_extract_symbols_snake_case() {
        let symbols = extract_symbols_from_query("Find the user_service function");
        assert!(symbols.iter().any(|s| s == "user_service"));
    }

    #[test]
    fn test_extract_symbols_screaming_snake() {
        let symbols = extract_symbols_from_query("Update MAX_RETRIES constant");
        assert!(symbols.iter().any(|s| s == "MAX_RETRIES"));
    }

    #[test]
    fn test_extract_symbols_filters_common_words() {
        let symbols = extract_symbols_from_query("the and for with this that");
        assert!(symbols.is_empty(), "Common words should be filtered out");
    }

    #[test]
    fn test_extract_symbols_dot_notation() {
        let symbols = extract_symbols_from_query("app.isPackaged returns true");
        assert!(symbols.iter().any(|s| s == "app.isPackaged"));
        assert!(symbols.iter().any(|s| s == "app"));
        assert!(symbols.iter().any(|s| s == "isPackaged"));
    }

    #[test]
    fn test_extract_symbols_lowercase() {
        let symbols = extract_symbols_from_query("undo the last render");
        assert!(symbols.iter().any(|s| s == "undo"));
        assert!(symbols.iter().any(|s| s == "render"));
    }

    #[test]
    fn test_build_context_empty_db() {
        let (_dir, db) = setup_empty_db();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);
        let builder = ContextBuilder::new("/tmp/test", &q, &t);
        let result = builder
            .build_context("nonexistent symbol", &BuildContextOptions::default())
            .unwrap();
        assert!(result.entry_points.is_empty());
        assert!(result.subgraph.nodes.is_empty());
    }

    #[test]
    fn test_build_context_with_data() {
        let (_dir, db) = setup_empty_db();
        let q = QueryBuilder::new(db.connection());

        // 插入测试节点
        let node = Node {
            id: "test-id-1".to_string(),
            kind: NodeKind::Function,
            name: "test_function".to_string(),
            qualified_name: "test_function".to_string(),
            file_path: "test.rs".to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        q.insert_node(&node).unwrap();

        let t = GraphTraverser::new(&q);
        let builder = ContextBuilder::new("/tmp/test", &q, &t);
        let result = builder
            .build_context("test_function", &BuildContextOptions::default())
            .unwrap();
        assert!(!result.entry_points.is_empty());
        assert_eq!(result.entry_points[0].name, "test_function");
    }

    #[test]
    fn test_explore_symbol() {
        let (_dir, db) = setup_empty_db();
        let q = QueryBuilder::new(db.connection());

        let node = Node {
            id: "explore-id-1".to_string(),
            kind: NodeKind::Function,
            name: "explore_target".to_string(),
            qualified_name: "explore_target".to_string(),
            file_path: "explore.rs".to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 10,
            ..Default::default()
        };
        q.insert_node(&node).unwrap();

        let t = GraphTraverser::new(&q);
        let builder = ContextBuilder::new("/tmp/test", &q, &t);
        let result = builder.explore("explore_target", 10).unwrap();
        assert!(!result.entry_points.is_empty());
        assert_eq!(result.entry_points[0].name, "explore_target");
    }

    #[test]
    fn test_format_markdown() {
        let (_dir, db) = setup_empty_db();
        let q = QueryBuilder::new(db.connection());

        let node = Node {
            id: "format-id-1".to_string(),
            kind: NodeKind::Function,
            name: "format_test".to_string(),
            qualified_name: "format_test".to_string(),
            file_path: "format.rs".to_string(),
            language: Language::Rust,
            start_line: 10,
            end_line: 20,
            signature: Some("(x: i32) -> bool".to_string()),
            ..Default::default()
        };
        q.insert_node(&node).unwrap();

        let t = GraphTraverser::new(&q);
        let builder = ContextBuilder::new("/tmp/test", &q, &t);
        let options = BuildContextOptions {
            include_code: false,
            ..Default::default()
        };
        let result = builder.build_context_formatted("format_test", &options).unwrap();
        assert!(result.contains("## Code Context"));
        assert!(result.contains("format_test"));
        assert!(result.contains("format.rs:10"));
    }
}
