//! SQL 查询构建器
//!
//! 对应 codegraph 的 src/db/QueryBuilder.ts
//! 封装所有节点/边/文件的 CRUD 操作与全文搜索。

use std::collections::HashMap;
use rusqlite::Connection;
use crate::error::CodeGraphResult;
use crate::types::*;
use super::models::{row_to_node, row_to_edge, row_to_file_entry, row_to_unresolved_reference};

/// 查询构建器：封装所有数据库 CRUD 操作
///
/// 持有 `&Connection` 引用，生命周期与 `DatabaseConnection` 绑定。
pub struct QueryBuilder<'a> {
    conn: &'a Connection,
}

impl<'a> QueryBuilder<'a> {
    /// 创建新的查询构建器
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// 获取底层连接引用
    pub fn connection(&self) -> &Connection {
        self.conn
    }


    // ── Node 操作 ──

    /// 插入或替换节点（基于 ID 主键）
    ///
    /// 使用 `INSERT OR REPLACE` 语义，重索引时自动覆盖旧记录。
    /// FTS5 触发器会同步更新全文搜索索引。
    pub fn insert_node(&self, node: &Node) -> CodeGraphResult<()> {
        let decorators = serde_json::to_string(&node.decorators)?;
        let type_parameters = serde_json::to_string(&node.type_parameters)?;
        let visibility: Option<&str> = node.visibility.map(|v| v.as_str());

        self.conn.execute(
            "INSERT OR REPLACE INTO nodes (
                id, kind, name, qualified_name, file_path, language,
                start_line, end_line, start_column, end_column,
                docstring, signature, visibility,
                is_exported, is_async, is_static, is_abstract,
                decorators, type_parameters, return_type, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                node.id,
                node.kind.as_str(),
                node.name,
                node.qualified_name,
                node.file_path,
                node.language.as_str(),
                node.start_line,
                node.end_line,
                node.start_column,
                node.end_column,
                node.docstring,
                node.signature,
                visibility,
                node.is_exported as i32,
                node.is_async as i32,
                node.is_static as i32,
                node.is_abstract as i32,
                decorators,
                type_parameters,
                node.return_type,
                node.updated_at,
            ],
        )?;
        Ok(())
    }

    /// R3b-7: 在事务中执行多个操作，保证原子性
    ///
    /// 使用 `unchecked_transaction()` 在当前连接上开启事务，
    /// 闭包内的所有 `*_inner` 方法都会在该事务中执行（不再各自开事务）。
    /// 闭包返回 Ok 时提交，返回 Err 时自动回滚（Transaction drop 时执行 ROLLBACK）。
    ///
    /// # 示例
    /// ```ignore
    /// queries.with_transaction(|q| {
    ///     q.delete_nodes_by_file_inner(rel_path)?;
    ///     q.insert_nodes_batch_inner(&nodes)?;
    ///     q.upsert_file_inner(&file)?;
    ///     Ok(())
    /// })?;
    /// ```
    pub fn with_transaction<F, T>(&self, f: F) -> CodeGraphResult<T>
    where
        F: FnOnce(&Self) -> CodeGraphResult<T>,
    {
        let tx = self.conn.unchecked_transaction()?;
        let result = f(self);
        match result {
            Ok(v) => {
                tx.commit()?;
                Ok(v)
            }
            Err(e) => {
                // 显式 rollback 并记录日志，避免依赖 Drop 时 ROLLBACK 失败被静默吞掉
                // （rusqlite Transaction::drop 的 ROLLBACK 错误被 #[allow(unused_must_use)] 忽略）
                if let Err(rb_err) = tx.rollback() {
                    tracing::error!(
                        "codegraph 事务回滚失败（原错误: {:?}）: {}",
                        e,
                        rb_err
                    );
                }
                Err(e)
            }
        }
    }

    /// 批量插入节点（单事务）
    pub fn insert_nodes_batch(&self, nodes: &[Node]) -> CodeGraphResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.insert_nodes_batch_inner(nodes)?;
        tx.commit()?;
        Ok(())
    }

    /// 批量插入节点（不开事务，供 with_transaction 闭包内调用）
    pub(crate) fn insert_nodes_batch_inner(&self, nodes: &[Node]) -> CodeGraphResult<()> {
        let mut stmt = self.conn.prepare(
            "INSERT OR REPLACE INTO nodes (
                id, kind, name, qualified_name, file_path, language,
                start_line, end_line, start_column, end_column,
                docstring, signature, visibility,
                is_exported, is_async, is_static, is_abstract,
                decorators, type_parameters, return_type, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        for node in nodes {
            let decorators = serde_json::to_string(&node.decorators)?;
            let type_parameters = serde_json::to_string(&node.type_parameters)?;
            let visibility: Option<&str> = node.visibility.map(|v| v.as_str());
            stmt.execute(rusqlite::params![
                node.id,
                node.kind.as_str(),
                node.name,
                node.qualified_name,
                node.file_path,
                node.language.as_str(),
                node.start_line,
                node.end_line,
                node.start_column,
                node.end_column,
                node.docstring,
                node.signature,
                visibility,
                node.is_exported as i32,
                node.is_async as i32,
                node.is_static as i32,
                node.is_abstract as i32,
                decorators,
                type_parameters,
                node.return_type,
                node.updated_at,
            ])?;
        }
        Ok(())
    }

    /// 按 ID 查询单个节点
    pub fn get_node_by_id(&self, id: &str) -> CodeGraphResult<Option<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE id = ?"
        )?;
        let mut rows = stmt.query_map([id], row_to_node)?;
        match rows.next() {
            Some(node) => Ok(Some(node?)),
            None => Ok(None),
        }
    }

    /// 按 ID 批量查询节点，返回 ID → Node 的映射
    pub fn get_nodes_by_ids(&self, ids: &[String]) -> CodeGraphResult<HashMap<String, Node>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders: Vec<&str> = ids.iter().map(|_| "?").collect();
        let sql = format!(
            "SELECT * FROM nodes WHERE id IN ({})",
            placeholders.join(", ")
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), row_to_node)?;
        let mut result = HashMap::new();
        for row in rows {
            let node = row?;
            result.insert(node.id.clone(), node);
        }
        Ok(result)
    }

    /// 按文件路径查询所有节点（按起始行排序）
    pub fn get_nodes_by_file(&self, file_path: &str) -> CodeGraphResult<Vec<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE file_path = ? ORDER BY start_line"
        )?;
        let rows = stmt.query_map([file_path], row_to_node)?;
        let mut nodes = Vec::new();
        for row in rows {
            nodes.push(row?);
        }
        Ok(nodes)
    }

    /// 删除单个节点（级联删除关联边与未解析引用）
    pub fn delete_node(&self, id: &str) -> CodeGraphResult<()> {
        self.conn.execute("DELETE FROM nodes WHERE id = ?", [id])?;
        Ok(())
    }

    /// 删除指定文件的所有节点（级联删除关联边与未解析引用）
    pub fn delete_nodes_by_file(&self, file_path: &str) -> CodeGraphResult<()> {
        self.delete_nodes_by_file_inner(file_path)
    }

    /// 删除指定文件的所有节点（不开事务，供 with_transaction 闭包内调用）
    pub(crate) fn delete_nodes_by_file_inner(&self, file_path: &str) -> CodeGraphResult<()> {
        self.conn.execute(
            "DELETE FROM nodes WHERE file_path = ?",
            [file_path],
        )?;
        Ok(())
    }

    /// 按名称查询节点（精确匹配）
    pub fn get_nodes_by_name(&self, name: &str) -> CodeGraphResult<Vec<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE name = ? ORDER BY file_path, start_line"
        )?;
        let rows = stmt.query_map([name], row_to_node)?;
        let mut nodes = Vec::new();
        for row in rows {
            nodes.push(row?);
        }
        Ok(nodes)
    }

    /// 按限定名查询节点（精确匹配）
    pub fn get_node_by_qualified_name(&self, qualified_name: &str) -> CodeGraphResult<Option<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE qualified_name = ? LIMIT 1"
        )?;
        let mut rows = stmt.query_map([qualified_name], row_to_node)?;
        match rows.next() {
            Some(node) => Ok(Some(node?)),
            None => Ok(None),
        }
    }

    /// 按 NodeKind 查询所有节点
    pub fn get_nodes_by_kind(&self, kind: NodeKind) -> CodeGraphResult<Vec<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE kind = ? ORDER BY file_path, start_line"
        )?;
        let rows = stmt.query_map([kind.as_str()], row_to_node)?;
        let mut nodes = Vec::new();
        for row in rows {
            nodes.push(row?);
        }
        Ok(nodes)
    }

    /// 查询依赖了指定文件的所有文件路径（跨文件边，排除 contains）
    pub fn get_dependency_file_paths(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT tgt.file_path AS fp
             FROM edges e
             JOIN nodes src ON src.id = e.source
             JOIN nodes tgt ON tgt.id = e.target
             WHERE src.file_path = ?
               AND e.kind != 'contains'
               AND tgt.file_path != ?"
        )?;
        let rows = stmt.query_map([file_path, file_path], |row| {
            row.get::<_, String>(0)
        })?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(row?);
        }
        Ok(paths)
    }

    /// 查询被指定文件依赖的所有文件路径（跨文件边，排除 contains）
    pub fn get_dependent_file_paths(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT src.file_path AS fp
             FROM edges e
             JOIN nodes tgt ON tgt.id = e.target
             JOIN nodes src ON src.id = e.source
             WHERE tgt.file_path = ?
               AND e.kind != 'contains'
               AND src.file_path != ?"
        )?;
        let rows = stmt.query_map([file_path, file_path], |row| {
            row.get::<_, String>(0)
        })?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(row?);
        }
        Ok(paths)
    }

    // ── Edge 操作 ──

    /// 插入边（重复边自动忽略，基于唯一索引 `idx_edges_identity`）
    pub fn insert_edge(&self, edge: &Edge) -> CodeGraphResult<()> {
        // R13-DEEP-003: 不再 unwrap_or_default 吞噬序列化失败。
        // 原实现序列化失败时返回空字符串 ""，存入 DB 后 row_to_edge 读取时
        // from_str("") 失败返回 None，导致元数据静默丢失且读写语义不一致。
        // 修复：序列化失败传播错误，调用方可据此感知并处理。
        let metadata: Option<String> = match edge.metadata.as_ref() {
            Some(v) => Some(serde_json::to_string(v)?),
            None => None,
        };
        let line: Option<i64> = edge.line.map(|l| l as i64);
        let col: Option<i64> = edge.column.map(|c| c as i64);
        let provenance: Option<&str> = edge.provenance.map(|p| p.as_str());

        self.conn.execute(
            "INSERT OR IGNORE INTO edges (source, target, kind, metadata, line, col, provenance)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                edge.source,
                edge.target,
                edge.kind.as_str(),
                metadata,
                line,
                col,
                provenance,
            ],
        )?;
        Ok(())
    }

    /// 批量插入边（单事务）
    pub fn insert_edges_batch(&self, edges: &[Edge]) -> CodeGraphResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.insert_edges_batch_inner(edges)?;
        tx.commit()?;
        Ok(())
    }

    /// 批量插入边（不开事务，供 with_transaction 闭包内调用）
    pub(crate) fn insert_edges_batch_inner(&self, edges: &[Edge]) -> CodeGraphResult<()> {
        let mut stmt = self.conn.prepare(
            "INSERT OR IGNORE INTO edges (source, target, kind, metadata, line, col, provenance)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )?;
        for edge in edges {
            // R13-DEEP-003: 同 insert_edge，不再 unwrap_or_default 吞噬序列化失败。
            let metadata: Option<String> = match edge.metadata.as_ref() {
                Some(v) => Some(serde_json::to_string(v)?),
                None => None,
            };
            let line: Option<i64> = edge.line.map(|l| l as i64);
            let col: Option<i64> = edge.column.map(|c| c as i64);
            let provenance: Option<&str> = edge.provenance.map(|p| p.as_str());
            stmt.execute(rusqlite::params![
                edge.source,
                edge.target,
                edge.kind.as_str(),
                metadata,
                line,
                col,
                provenance,
            ])?;
        }
        Ok(())
    }

    /// 查询节点的出边
    ///
    /// `kinds` 为 None 时查询所有类型的出边；为 Some 时仅查询指定类型。
    pub fn get_outgoing_edges(
        &self,
        node_id: &str,
        kinds: Option<&[EdgeKind]>,
    ) -> CodeGraphResult<Vec<Edge>> {
        self.query_edges("source", node_id, kinds)
    }

    /// 查询节点的入边
    pub fn get_incoming_edges(
        &self,
        node_id: &str,
        kinds: Option<&[EdgeKind]>,
    ) -> CodeGraphResult<Vec<Edge>> {
        self.query_edges("target", node_id, kinds)
    }

    /// 查询两个节点之间的所有边
    pub fn get_edges_between(&self, source: &str, target: &str) -> CodeGraphResult<Vec<Edge>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM edges WHERE source = ? AND target = ?"
        )?;
        let rows = stmt.query_map([source, target], row_to_edge)?;
        let mut edges = Vec::new();
        for row in rows {
            edges.push(row?);
        }
        Ok(edges)
    }

    /// 删除两个节点之间指定类型的边
    pub fn delete_edges(&self, source: &str, target: &str, kind: Option<&EdgeKind>) -> CodeGraphResult<()> {
        match kind {
            Some(k) => {
                self.conn.execute(
                    "DELETE FROM edges WHERE source = ? AND target = ? AND kind = ?",
                    rusqlite::params![source, target, k.as_str()],
                )?;
            }
            None => {
                self.conn.execute(
                    "DELETE FROM edges WHERE source = ? AND target = ?",
                    [source, target],
                )?;
            }
        }
        Ok(())
    }

    /// 内部辅助：按 direction 列查询节点关联的边
    fn query_edges(
        &self,
        direction_col: &str,
        node_id: &str,
        kinds: Option<&[EdgeKind]>,
    ) -> CodeGraphResult<Vec<Edge>> {
        let kind_slice = kinds.unwrap_or(&[]);
        let sql = if kind_slice.is_empty() {
            format!("SELECT * FROM edges WHERE {} = ? ORDER BY line", direction_col)
        } else {
            let placeholders: Vec<&str> = kind_slice.iter().map(|_| "?").collect();
            format!(
                "SELECT * FROM edges WHERE {} = ? AND kind IN ({}) ORDER BY line",
                direction_col,
                placeholders.join(", ")
            )
        };

        let kind_strs: Vec<String> = kind_slice.iter().map(|k| k.as_str().to_string()).collect();
        let mut param_values: Vec<&dyn rusqlite::ToSql> = vec![&node_id];
        for s in &kind_strs {
            param_values.push(s);
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(param_values.as_slice(), row_to_edge)?;
        let mut edges = Vec::new();
        for row in rows {
            edges.push(row?);
        }
        Ok(edges)
    }

    // ── 全文搜索 ──

    /// 全文搜索节点
    ///
    /// 使用 FTS5 的 bm25 评分函数排序。查询词按空白拆分，每个词作为前缀匹配。
    /// `options.kinds` 和 `options.languages` 可选用于过滤结果。
    pub fn search_nodes(
        &self,
        query: &str,
        options: &SearchOptions,
    ) -> CodeGraphResult<Vec<SearchResult>> {
        let fts_query = build_fts_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }

        let mut sql = String::from(
            "SELECT n.*, bm25(nodes_fts) as score \
             FROM nodes_fts \
             JOIN nodes n ON n.id = nodes_fts.id \
             WHERE nodes_fts MATCH ?",
        );
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(fts_query)];

        if !options.kinds.is_empty() {
            let placeholders: Vec<&str> = options.kinds.iter().map(|_| "?").collect();
            sql.push_str(&format!(" AND n.kind IN ({})", placeholders.join(", ")));
            for kind in &options.kinds {
                params.push(Box::new(kind.as_str().to_string()));
            }
        }

        if !options.languages.is_empty() {
            let placeholders: Vec<&str> = options.languages.iter().map(|_| "?").collect();
            sql.push_str(&format!(" AND n.language IN ({})", placeholders.join(", ")));
            for lang in &options.languages {
                params.push(Box::new(lang.as_str().to_string()));
            }
        }

        // path: 过滤 —— file_path 不区分大小写子串（多值 OR'd）
        if !options.path_contains.is_empty() {
            let conds: Vec<&str> = options
                .path_contains
                .iter()
                .map(|_| "LOWER(n.file_path) LIKE '%' || LOWER(?) || '%'")
                .collect();
            sql.push_str(&format!(" AND ({})", conds.join(" OR ")));
            for p in &options.path_contains {
                params.push(Box::new(p.clone()));
            }
        }

        // name: 过滤 —— node.name 不区分大小写子串（多值 OR'd）
        if !options.name_contains.is_empty() {
            let conds: Vec<&str> = options
                .name_contains
                .iter()
                .map(|_| "LOWER(n.name) LIKE '%' || LOWER(?) || '%'")
                .collect();
            sql.push_str(&format!(" AND ({})", conds.join(" OR ")));
            for p in &options.name_contains {
                params.push(Box::new(p.clone()));
            }
        }

        sql.push_str(" ORDER BY bm25(nodes_fts) LIMIT ?");
        params.push(Box::new(options.limit as i64));

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), |row| {
            let node = row_to_node(row)?;
            let score: f64 = row.get("score")?;
            Ok(SearchResult {
                node,
                score: -score, // bm25 返回负值（越小越好），取反使越大越好
                highlights: Vec::new(),
            })
        })?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }

        // 段匹配回退：FTS5 默认 unicode61 分词无法拆开 camelCase（getUserById）与连续中文，
        // 导致“byId / 用户名中段词”这类查询命不中。当 FTS 命中不足时，用
        // “全小写 name 包含每个查询段”的名内子串匹配兜底，补齐这两类召回。
        self.fill_search_results_from_segments(query, &mut results, options)?;

        Ok(results)
    }

    /// 段匹配回退填充：对 FTS 未拿满的结果，追加按列名/中文「包含每一段」匹配的节点。
    ///
    /// - 全小写后匹配，天然命中 `getUserById` 中的 `byid`（FTS 拆不开的驼峰中断词）。
    /// - 需所有查询段都包含，避免 FTS 的 OR 引入无关噪音。
    /// - 仅当 FTS 命中不足时才执行，避免在大仓库全表 LIKE 拖慢正常检索。
    fn fill_search_results_from_segments(
        &self,
        query: &str,
        results: &mut Vec<SearchResult>,
        options: &SearchOptions,
    ) -> CodeGraphResult<()> {
        if results.len() >= options.limit {
            return Ok(());
        }
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.trim_matches(|c: char| c == '"' || c.is_whitespace()).to_string())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Ok(());
        }

        let mut sql = String::from(
            "SELECT n.* FROM nodes n WHERE 1=1 \
             AND LOWER(n.name) LIKE ? ESCAPE '\\'",
        );
        // 每个查询段都必须命中（AND 关系），保证精确
        for _ in tokens.iter().skip(1) {
            sql.push_str(" AND LOWER(n.name) LIKE ? ESCAPE '\\'");
        }
        if !options.kinds.is_empty() {
            let placeholders: Vec<&str> = options.kinds.iter().map(|_| "?").collect();
            sql.push_str(&format!(" AND n.kind IN ({})", placeholders.join(", ")));
        }
        if !options.languages.is_empty() {
            let placeholders: Vec<&str> = options.languages.iter().map(|_| "?").collect();
            sql.push_str(&format!(" AND n.language IN ({})", placeholders.join(", ")));
        }
        if !options.path_contains.is_empty() {
            let conds: Vec<&str> = options
                .path_contains
                .iter()
                .map(|_| "LOWER(n.file_path) LIKE '%' || LOWER(?) || '%'")
                .collect();
            sql.push_str(&format!(" AND ({})", conds.join(" OR ")));
        }
        if !options.name_contains.is_empty() {
            let conds: Vec<&str> = options
                .name_contains
                .iter()
                .map(|_| "LOWER(n.name) LIKE '%' || LOWER(?) || '%'")
                .collect();
            sql.push_str(&format!(" AND ({})", conds.join(" OR ")));
        }
        // 短名的符号命中概率更高，先返回短的
        sql.push_str(" ORDER BY length(n.name) ASC LIMIT ?");

        let remaining = options.limit.saturating_sub(results.len());
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        for t in tokens {
            params.push(Box::new(format!("%{}%", like_escape(&t.to_lowercase()))));
        }
        for kind in &options.kinds {
            params.push(Box::new(kind.as_str().to_string()));
        }
        for lang in &options.languages {
            params.push(Box::new(lang.as_str().to_string()));
        }
        for p in &options.path_contains {
            params.push(Box::new(p.clone()));
        }
        for n in &options.name_contains {
            params.push(Box::new(n.clone()));
        }
        // LIMIT ? —— 追加顺序与 SQL 占位符一致（token/kinds/lang/path/name 后）
        params.push(Box::new(remaining as i64));

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), |row| {
            let node = row_to_node(row)?;
            Ok((node, -1.0_f64 * (results.len() as f64)))
        })?;

        let mut seen: std::collections::HashSet<String> =
            results.iter().map(|r| r.node.id.clone()).collect();
        let mut extra: Vec<SearchResult> = Vec::new();
        for row in rows {
            let (node, fake): (Node, f64) = row?;
            if seen.insert(node.id.clone()) {
                extra.push(SearchResult {
                    node,
                    score: fake,
                    highlights: Vec::new(),
                });
                if extra.len() >= remaining {
                    break;
                }
            }
        }
        results.extend(extra);
        Ok(())
    }

    // ── File 操作 ──

    /// 插入或更新文件记录
    pub fn upsert_file(&self, file: &FileEntry) -> CodeGraphResult<()> {
        self.upsert_file_inner(file)
    }

    /// 插入或更新文件记录（不开事务，供 with_transaction 闭包内调用）
    pub(crate) fn upsert_file_inner(&self, file: &FileEntry) -> CodeGraphResult<()> {
        let errors = serde_json::to_string(&file.errors)?;

        self.conn.execute(
            "INSERT OR REPLACE INTO files (
                path, content_hash, language, size, modified_at, indexed_at, node_count, errors
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                file.path,
                file.content_hash,
                file.language.as_str(),
                file.size,
                file.modified_at,
                file.indexed_at,
                file.node_count,
                errors,
            ],
        )?;
        Ok(())
    }

    /// 按路径查询单个文件记录
    pub fn get_file(&self, path: &str) -> CodeGraphResult<Option<FileEntry>> {
        let mut stmt = self.conn.prepare("SELECT * FROM files WHERE path = ?")?;
        let mut rows = stmt.query_map([path], row_to_file_entry)?;
        match rows.next() {
            Some(file) => Ok(Some(file?)),
            None => Ok(None),
        }
    }

    /// 查询所有已追踪的文件记录
    pub fn get_all_files(&self) -> CodeGraphResult<Vec<FileEntry>> {
        let mut stmt = self.conn.prepare("SELECT * FROM files ORDER BY path")?;
        let rows = stmt.query_map([], row_to_file_entry)?;
        let mut files = Vec::new();
        for row in rows {
            files.push(row?);
        }
        Ok(files)
    }

    /// 删除文件记录及其所有节点（级联删除关联边与未解析引用）
    pub fn delete_file(&self, path: &str) -> CodeGraphResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.delete_file_inner(path)?;
        tx.commit()?;
        Ok(())
    }

    /// 删除文件记录及其所有节点（不开事务，供 with_transaction 闭包内调用）
    ///
    /// 调用 `delete_nodes_by_file_inner` 删除节点（级联删除关联边与未解析引用），
    /// 再删除文件记录本身。
    pub(crate) fn delete_file_inner(&self, path: &str) -> CodeGraphResult<()> {
        // 先删节点（触发 FK 级联删除 edges 和 unresolved_refs）
        self.delete_nodes_by_file_inner(path)?;
        // 再删文件记录
        self.conn.execute("DELETE FROM files WHERE path = ?", [path])?;
        Ok(())
    }

    /// 按内容哈希查询文件（用于增量同步判断文件是否变更）
    pub fn get_files_by_hash(&self, content_hash: &str) -> CodeGraphResult<Vec<FileEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM files WHERE content_hash = ?"
        )?;
        let rows = stmt.query_map([content_hash], row_to_file_entry)?;
        let mut files = Vec::new();
        for row in rows {
            files.push(row?);
        }
        Ok(files)
    }

    // ── 未解析引用操作 ──

    /// 批量插入未解析引用
    ///
    /// 使用 `INSERT OR REPLACE` 语义，重索引时自动覆盖旧记录。
    /// `from_node_id` 外键级联：删除节点时自动删除关联的未解析引用。
    pub fn insert_unresolved_references_batch(
        &self,
        refs: &[UnresolvedReference],
    ) -> CodeGraphResult<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        self.insert_unresolved_references_batch_inner(refs)?;
        tx.commit()?;
        Ok(())
    }

    /// 批量插入未解析引用（不开事务，供 with_transaction 闭包内调用）
    pub(crate) fn insert_unresolved_references_batch_inner(
        &self,
        refs: &[UnresolvedReference],
    ) -> CodeGraphResult<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut stmt = self.conn.prepare(
            "INSERT OR REPLACE INTO unresolved_refs
                (from_node_id, reference_name, reference_kind, line, col, candidates, file_path, language)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        for r in refs {
            let candidates = serde_json::to_string(&r.candidates).unwrap_or_else(|_| "[]".into());
            stmt.execute(rusqlite::params![
                r.from_node_id,
                r.reference_name,
                r.reference_kind,
                r.line,
                r.column,
                candidates,
                r.file_path,
                r.language.as_str(),
            ])?;
        }
        Ok(())
    }

    /// 获取所有未解析引用
    pub fn get_all_unresolved_references(&self) -> CodeGraphResult<Vec<UnresolvedReference>> {
        let mut stmt = self.conn.prepare(
            "SELECT from_node_id, reference_name, reference_kind, line, col, candidates, file_path, language
             FROM unresolved_refs ORDER BY file_path, line",
        )?;
        let rows = stmt.query_map([], row_to_unresolved_reference)?;
        let mut refs = Vec::new();
        for row in rows {
            refs.push(row?);
        }
        Ok(refs)
    }

    /// 获取指定文件的未解析引用数量
    pub fn get_unresolved_references_count(&self) -> CodeGraphResult<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM unresolved_refs",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// 删除指定文件的所有未解析引用
    pub fn delete_unresolved_references_by_file(&self, file_path: &str) -> CodeGraphResult<()> {
        self.conn.execute(
            "DELETE FROM unresolved_refs WHERE file_path = ?",
            [file_path],
        )?;
        Ok(())
    }

    /// 删除指定的已解析引用（按 from_node_id + reference_name + reference_kind 三元组）
    ///
    /// 用于解析成功后清理 `unresolved_refs` 表，使后续统计准确。
    pub fn delete_resolved_references(
        &self,
        resolved: &[(String, String, String)],
    ) -> CodeGraphResult<()> {
        if resolved.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "DELETE FROM unresolved_refs
                 WHERE from_node_id = ? AND reference_name = ? AND reference_kind = ?",
            )?;
            for (node_id, name, kind) in resolved {
                stmt.execute(rusqlite::params![node_id, name, kind])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 按限定名查询所有节点（精确匹配，返回全部候选）
    ///
    /// 用于引用解析：当 `reference_name` 形如 `Type::method` 时，
    /// 直接与 `qualified_name` 精确匹配以定位目标节点。
    pub fn get_nodes_by_qualified_name_exact(
        &self,
        qualified_name: &str,
    ) -> CodeGraphResult<Vec<Node>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM nodes WHERE qualified_name = ? ORDER BY file_path, start_line",
        )?;
        let rows = stmt.query_map([qualified_name], row_to_node)?;
        let mut nodes = Vec::new();
        for row in rows {
            nodes.push(row?);
        }
        Ok(nodes)
    }

    /// 获取所有节点的名称集合（用于快速预过滤）
    pub fn get_all_node_names(&self) -> CodeGraphResult<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT name FROM nodes")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row?);
        }
        Ok(names)
    }

    // ── 统计 ──

    /// 获取图谱统计信息
    pub fn get_stats(&self) -> CodeGraphResult<GraphStats> {
        let node_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
        let edge_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))?;
        let file_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))?;

        let nodes_by_kind = self.count_grouped("SELECT kind, COUNT(*) FROM nodes GROUP BY kind")?;
        let edges_by_kind = self.count_grouped("SELECT kind, COUNT(*) FROM edges GROUP BY kind")?;
        let files_by_language =
            self.count_grouped("SELECT language, COUNT(*) FROM files GROUP BY language")?;

        let db_size_bytes = self
            .conn
            .path()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);

        let last_updated: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(updated_at), 0) FROM nodes", [], |row| {
                row.get(0)
            })
            .unwrap_or(0);

        Ok(GraphStats {
            node_count: node_count as usize,
            edge_count: edge_count as usize,
            file_count: file_count as usize,
            nodes_by_kind,
            edges_by_kind,
            files_by_language,
            db_size_bytes,
            last_updated,
        })
    }

    /// 内部辅助：执行 `SELECT key, COUNT(*) ... GROUP BY key` 并返回 HashMap
    fn count_grouped(&self, sql: &str) -> CodeGraphResult<HashMap<String, usize>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (key, count) = row?;
            map.insert(key, count);
        }
        Ok(map)
    }
}

/// 构建 FTS5 查询字符串
///
/// 将用户输入按空白拆分，每个词包裹在双引号中（转义内部引号）并追加 `*`
/// 实现前缀匹配。各词之间用 `OR` 连接，使“任一词命中即可”成为候选，
/// 再由 bm25 排序 + min_score 过滤。这是针对 codegraph_explore 的修复：
/// 旧实现用空格（FTS5 隐式 AND）连接多关键词，而 explore 的 query 常是一整句
/// 自然语言（如「正式考试 与 模拟考试 的区别 examinfo exam_status exam_source」），
/// AND 要求同一节点同时含 ALL 关键词，几乎永不满足 → 常返回空。改用 OR 后
/// 任意关键词命中即可入候选，配合排序大幅提升召回率。
///
/// 示例：`"calculate total"` → `"calculate"* OR "total"*`
fn build_fts_query(query: &str) -> String {
    query
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|t| {
            let escaped = t.replace('"', "\"\"");
            format!("\"{}\"*", escaped)
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// 转义 LIKE 模式中的通配符（配合 `ESCAPE '\'` 使用），把用户输入当作字面量匹配
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// 结构化搜索查询解析结果（移植自原版 `search/query-parser.ts`）
#[derive(Debug, Clone, Default)]
pub struct ParsedSearchQuery {
    /// 自由文本部分（交由 FTS），可能为空
    pub text: String,
    /// `kind:` 过滤（OR'd）
    pub kinds: Vec<NodeKind>,
    /// `lang:`/`language:` 过滤（OR'd）
    pub languages: Vec<Language>,
    /// `path:` 过滤（file_path 不区分大小写子串，OR'd）
    pub path_contains: Vec<String>,
    /// `name:` 过滤（node.name 不区分大小写子串，OR'd）
    pub name_contains: Vec<String>,
}

/// 去掉值外围的一对双引号，让 `path:"my dir/file"` 能保留内部空格
fn unquote_search_value(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// 解析结构化搜索查询，如 `kind:method name:auth path:src/api authenticate`。
///
/// 支持 `kind:` / `lang:`（别名 `language:`）/ `path:` / `name:` 限定符，
/// 值可加双引号以保留内部空格。解析出的限定符转为过滤项，剩余分词作为
/// 自由文本交给 FTS。未知的字段前缀（如 `foo:bar`、`TODO:`）原样作为自由
/// 文本透传，避免因解析失败而丢结果。与 FTS 组合：过滤narrow结果集，FTS 在
/// 过滤后的集合内排序。移植自原版 `src/search/query-parser.ts` 的 parseQuery。
pub fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    use std::str::FromStr as _;

    let mut out = ParsedSearchQuery::default();

    // 分词：按空白切分，但保留引号内的空格作为同一 token 的一部分
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut tokens: Vec<String> = Vec::new();
    while i < n {
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        while i < n && !chars[i].is_whitespace() {
            if chars[i] == '"' {
                let mut j = i + 1;
                let mut closed = false;
                while j < n {
                    if chars[j] == '"' {
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    // 未闭合引号：吞掉剩余输入，宽容处理
                    i = n;
                    break;
                }
                i = j + 1;
                continue;
            }
            i += 1;
        }
        tokens.push(chars[start..i].iter().collect());
    }

    let mut text_parts: Vec<String> = Vec::new();
    for tok in tokens {
        // 提取 `key:value`
        let colon = match tok.find(':') {
            Some(c) if c > 0 && c < tok.len() - 1 => c,
            _ => {
                text_parts.push(tok);
                continue;
            }
        };
        let key = tok[..colon].to_lowercase();
        let value_raw = unquote_search_value(&tok[colon + 1..]);
        if value_raw.is_empty() {
            text_parts.push(tok);
            continue;
        }
        match key.as_str() {
            "kind" => match NodeKind::from_str(&value_raw.to_lowercase()) {
                Ok(k) => out.kinds.push(k),
                Err(_) => text_parts.push(tok),
            },
            "lang" | "language" => match Language::from_str(&value_raw.to_lowercase()) {
                Ok(l) => out.languages.push(l),
                Err(_) => text_parts.push(tok),
            },
            "path" => out.path_contains.push(value_raw),
            "name" => out.name_contains.push(value_raw),
            _ => text_parts.push(tok),
        }
    }

    out.text = text_parts.join(" ").trim().to_string();
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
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
    fn test_build_fts_query() {
        assert_eq!(build_fts_query("calculate"), r#""calculate"*"#);
        assert_eq!(build_fts_query("calculate total"), r#""calculate"* OR "total"*"#);
        assert_eq!(build_fts_query(""), "");
        assert_eq!(build_fts_query("   "), "");
        // 特殊字符转义
        assert_eq!(build_fts_query(r#"a"b"#), r#""a""b"*"#);
    }

    #[test]
    fn test_parse_search_query_kind_lang_path_name() {
        let p = parse_search_query("kind:method name:auth path:src/api authenticate");
        assert_eq!(p.kinds, vec![NodeKind::Method]);
        assert_eq!(p.name_contains, vec!["auth".to_string()]);
        assert_eq!(p.path_contains, vec!["src/api".to_string()]);
        assert_eq!(p.text, "authenticate");
    }

    #[test]
    fn test_parse_search_query_quoted_path_and_free_text() {
        let p = parse_search_query(r#"path:"my dir/file" kind:class fmt"#);
        assert_eq!(p.path_contains, vec!["my dir/file".to_string()]);
        assert_eq!(p.kinds, vec![NodeKind::Class]);
        assert_eq!(p.text, "fmt");
    }

    #[test]
    fn test_parse_search_query_unknown_prefix_passthrough() {
        // TODO: 这类未知前缀应作为自由文本透传，不因解析失败丢结果
        let p = parse_search_query(r#"TODO: FIXME foo:bar calculate"#);
        assert_eq!(p.text, "TODO: FIXME foo:bar calculate");
        assert!(p.kinds.is_empty());
        assert!(p.languages.is_empty());
    }

    #[test]
    fn test_parse_search_query_lang_alias_and_unknown_kind_passthrough() {
        let p = parse_search_query("language:php kind:whatever calculate");
        // language: 别名生效
        assert_eq!(p.languages, vec![Language::Php]);
        // 未知 kind 值透传为自由文本
        assert!(p.kinds.is_empty());
        assert_eq!(p.text, "kind:whatever calculate");
    }

    #[test]
    fn test_parse_search_query_nothing_parsed_is_free_text() {
        // 空查询或无限定符：全部是自由文本
        assert_eq!(parse_search_query("").text, "");
        assert_eq!(parse_search_query("just some words").text, "just some words");
    }

    #[test]
    fn test_search_node_path_and_name_filters() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "n1".to_string(),
            kind: NodeKind::Method,
            name: "doAuth".to_string(),
            qualified_name: "AuthService::doAuth".to_string(),
            file_path: "src/api/auth.php".to_string(),
            language: Language::Php,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "n2".to_string(),
            kind: NodeKind::Function,
            name: "helper".to_string(),
            qualified_name: "helper".to_string(),
            file_path: "src/util/helper.php".to_string(),
            language: Language::Php,
            ..Default::default()
        })
        .unwrap();

        // path 过滤（子串、不区分大小写）
        let r = qb
            .search_nodes(
                "doAuth",
                &SearchOptions {
                    path_contains: vec!["src/API".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].node.name, "doAuth");

        // name 过滤（子串、不区分大小写）
        let r = qb
            .search_nodes(
                "Helper",
                &SearchOptions {
                    name_contains: vec!["helper".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].node.name, "helper");

        // name 过滤不匹配时返回空
        let r = qb
            .search_nodes(
                "doAuth",
                &SearchOptions {
                    path_contains: vec!["src/util".to_string()],
                    name_contains: vec!["nope".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.is_empty(), "path+name 组合过滤应严格收窄结果");
    }

    #[test]
    fn test_batch_insert_nodes() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        let nodes = vec![
            Node {
                id: "batch_1".to_string(),
                kind: NodeKind::Function,
                name: "f1".to_string(),
                qualified_name: "src/a.rs::f1".to_string(),
                file_path: "src/a.rs".to_string(),
                language: Language::Rust,
                updated_at: 100,
                ..Default::default()
            },
            Node {
                id: "batch_2".to_string(),
                kind: NodeKind::Struct,
                name: "S1".to_string(),
                qualified_name: "src/a.rs::S1".to_string(),
                file_path: "src/a.rs".to_string(),
                language: Language::Rust,
                updated_at: 100,
                ..Default::default()
            },
        ];
        qb.insert_nodes_batch(&nodes).unwrap();

        assert!(qb.get_node_by_id("batch_1").unwrap().is_some());
        assert!(qb.get_node_by_id("batch_2").unwrap().is_some());

        let file_nodes = qb.get_nodes_by_file("src/a.rs").unwrap();
        assert_eq!(file_nodes.len(), 2);
    }

    #[test]
    fn test_batch_insert_edges() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "a".to_string(),
            kind: NodeKind::Function,
            name: "a".to_string(),
            qualified_name: "a".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "b".to_string(),
            kind: NodeKind::Function,
            name: "b".to_string(),
            qualified_name: "b".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();

        let edges = vec![
            Edge {
                source: "a".to_string(),
                target: "b".to_string(),
                kind: EdgeKind::Calls,
                ..Default::default()
            },
            Edge {
                source: "a".to_string(),
                target: "b".to_string(),
                kind: EdgeKind::References,
                ..Default::default()
            },
        ];
        qb.insert_edges_batch(&edges).unwrap();

        let outgoing = qb.get_outgoing_edges("a", None).unwrap();
        assert_eq!(outgoing.len(), 2);
    }

    #[test]
    fn test_edge_uniqueness() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "x".to_string(),
            kind: NodeKind::Function,
            name: "x".to_string(),
            qualified_name: "x".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "y".to_string(),
            kind: NodeKind::Function,
            name: "y".to_string(),
            qualified_name: "y".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();

        let edge = Edge {
            source: "x".to_string(),
            target: "y".to_string(),
            kind: EdgeKind::Calls,
            line: Some(10),
            ..Default::default()
        };
        qb.insert_edge(&edge).unwrap();
        // 重复插入应被忽略
        qb.insert_edge(&edge).unwrap();

        let outgoing = qb.get_outgoing_edges("x", None).unwrap();
        assert_eq!(outgoing.len(), 1);
    }

    #[test]
    fn test_filtered_edge_query() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "s".to_string(),
            kind: NodeKind::Function,
            name: "s".to_string(),
            qualified_name: "s".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "t".to_string(),
            kind: NodeKind::Function,
            name: "t".to_string(),
            qualified_name: "t".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();

        qb.insert_edge(&Edge {
            source: "s".to_string(),
            target: "t".to_string(),
            kind: EdgeKind::Calls,
            ..Default::default()
        })
        .unwrap();
        qb.insert_edge(&Edge {
            source: "s".to_string(),
            target: "t".to_string(),
            kind: EdgeKind::References,
            ..Default::default()
        })
        .unwrap();

        // 过滤 Calls
        let calls = qb
            .get_outgoing_edges("s", Some(&[EdgeKind::Calls]))
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].kind, EdgeKind::Calls);

        // 过滤多个类型
        let both = qb
            .get_outgoing_edges(
                "s",
                Some(&[EdgeKind::Calls, EdgeKind::References]),
            )
            .unwrap();
        assert_eq!(both.len(), 2);
    }

    #[test]
    fn test_search_with_filters() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "rust_func".to_string(),
            kind: NodeKind::Function,
            name: "calculate".to_string(),
            qualified_name: "src/main.rs::calculate".to_string(),
            file_path: "src/main.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "py_func".to_string(),
            kind: NodeKind::Function,
            name: "calculate".to_string(),
            qualified_name: "src/main.py::calculate".to_string(),
            file_path: "src/main.py".to_string(),
            language: Language::Python,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();

        // 无过滤
        let all = qb
            .search_nodes("calculate", &SearchOptions::default())
            .unwrap();
        assert_eq!(all.len(), 2);

        // 过滤 Rust
        let rust_only = qb
            .search_nodes(
                "calculate",
                &SearchOptions {
                    languages: vec![Language::Rust],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(rust_only.len(), 1);
        assert_eq!(rust_only[0].node.language, Language::Rust);

        // 过滤类型
        let funcs = qb
            .search_nodes(
                "calculate",
                &SearchOptions {
                    kinds: vec![NodeKind::Function],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(funcs.len(), 2);
    }

    /// 段匹配回退回归：FTS5 unicode61 无法拆开驼峰/连续中文，
    /// `getUserById` 搜中段词 `byId`、`获取用户` 搜 `用户` 时应能命中。
    #[test]
    fn test_search_segment_fallback_camelcase_and_cjk() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        for (id, name) in [
            ("camel_func", "getUserById"),
            ("snake_func", "get_user_by_id"),
            ("cjk_func", "获取用户"),
        ] {
            qb.insert_node(&Node {
                id: id.to_string(),
                kind: NodeKind::Function,
                name: name.to_string(),
                qualified_name: format!("src/x.rs::{}", name),
                file_path: "src/x.rs".to_string(),
                language: Language::Rust,
                updated_at: 1,
                ..Default::default()
            })
            .unwrap();
        }

        let opts = SearchOptions {
            limit: 20,
            ..Default::default()
        };
        // camelCase 中段词：FTS 拆不开，靠段回退命中
        let camel = qb.search_nodes("byId", &opts).unwrap();
        assert!(
            camel.iter().any(|r| r.node.name == "getUserById"),
            "byId 应命中 getUserById"
        );
        // 中文中间词：FTS 拆不开连续 CJK，靠段回退命中
        let cjk = qb.search_nodes("用户", &opts).unwrap();
        assert!(
            cjk.iter().any(|r| r.node.name == "获取用户"),
            "用户 应命中 获取用户"
        );
        // snake_case 中段词：unicode61 已按 _ 拆分，FTS 即可命中
        let snake = qb.search_nodes("user", &opts).unwrap();
        assert!(
            snake.iter().any(|r| r.node.name == "get_user_by_id"),
            "user 应命中 get_user_by_id"
        );
    }

    /// R2.6-回归：自然语言多关键词曾被 implicit AND 语义坑掉导致 explore 返回空。
    /// codegraph_explore 的 query 是一整句（如「正式考试 与 模拟考试 的区别 examinfo
    /// exam_status exam_source」），旧 build_fts_query 用空格连接（FTS5 隐式 AND），
    /// 要求同一节点同时含 ALL 关键词，几乎永不满足 → 返回空。修复为 OR 语义后，
    /// 应能召回与任一关键词相关的 exam 节点。本测试先验证单关键词可命中，再验证
    /// 完整自然语言 query 能召回 exam 相关节点，防止 AND 语义回潮。
    #[test]
    fn test_natural_language_explore_recovers_with_or_semantics() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        // 插入一个含 exam 相关标识符与中文 docstring 的节点
        qb.insert_node(&Node {
            id: "exam_ctrl".to_string(),
            kind: NodeKind::Method,
            name: "diffExamAndMock".to_string(),
            qualified_name: "src/ExamController.php::diffExamAndMock".to_string(),
            file_path: "src/ExamController.php".to_string(),
            language: Language::Php,
            docstring: Some("正式考试和模拟考试的区别，exam_status 与 exam_source 不同".to_string()),
            signature: Some("public function diffExamAndMock()".to_string()),
            ..Default::default()
        })
        .unwrap();
        // 再插入一个零散的 exam_source 字段节点
        qb.insert_node(&Node {
            id: "exam_source_col".to_string(),
            kind: NodeKind::Field,
            name: "exam_source".to_string(),
            qualified_name: "Exam::exam_source".to_string(),
            file_path: "src/Models/Exam.php".to_string(),
            language: Language::Php,
            signature: Some("public ?string exam_source".to_string()),
            ..Default::default()
        })
        .unwrap();

        // 1) 单一清晰关键词 search 应能命中 exam_source 字段
        let single = qb
            .search_nodes("exam_source", &SearchOptions::default())
            .unwrap();
        assert!(!single.is_empty(), "单关键词应能命中索引");

        // 2) 全套自然语言 query（同聊天记录）→ AND 语义下旧实现返回 0；
        //    OR 修复后应能召回 exam 相关节点。
        let nl = "正式考试 与 模拟考试 的区别 examinfo exam_status exam_source";
        let results = qb.search_nodes(nl, &SearchOptions::default()).unwrap();
        assert!(
            !results.is_empty(),
            "OR 修复后多关键词自然语言 query 应命中 exam 相关节点"
        );
        // 关键：必须召回 exam_source 字段与含中文 docstring 的 Exam 方法节点
        let names: HashSet<String> = results
            .iter()
            .map(|r| r.node.id.clone())
            .collect();
        assert!(
            names.contains("exam_source_col"),
            "应召回 exam_source 字段节点"
        );
        assert!(names.contains("exam_ctrl"), "应召回含中文 docstring 的方法节点");
    }

    #[test]
    fn test_get_stats() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "n1".to_string(),
            kind: NodeKind::Function,
            name: "f".to_string(),
            qualified_name: "f".to_string(),
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();
        qb.upsert_file(&FileEntry {
            path: "a.rs".to_string(),
            content_hash: "h1".to_string(),
            language: Language::Rust,
            size: 100,
            modified_at: 1,
            indexed_at: 2,
            node_count: 1,
            errors: Vec::new(),
        })
        .unwrap();

        let stats = qb.get_stats().unwrap();
        assert_eq!(stats.node_count, 1);
        assert_eq!(stats.file_count, 1);
        assert_eq!(stats.nodes_by_kind.get("function"), Some(&1));
        assert_eq!(stats.files_by_language.get("rust"), Some(&1));
    }

    #[test]
    fn test_delete_node_cascades_edges() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "p".to_string(),
            kind: NodeKind::Function,
            name: "p".to_string(),
            qualified_name: "p".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_node(&Node {
            id: "q".to_string(),
            kind: NodeKind::Function,
            name: "q".to_string(),
            qualified_name: "q".to_string(),
            file_path: "f.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();
        qb.insert_edge(&Edge {
            source: "p".to_string(),
            target: "q".to_string(),
            kind: EdgeKind::Calls,
            ..Default::default()
        })
        .unwrap();

        // 删除 p，应级联删除其出边
        qb.delete_node("p").unwrap();
        assert!(qb.get_node_by_id("p").unwrap().is_none());
        let remaining_edges = qb.get_outgoing_edges("p", None).unwrap();
        assert_eq!(remaining_edges.len(), 0);
        // q 的入边也应被删除
        let incoming = qb.get_incoming_edges("q", None).unwrap();
        assert_eq!(incoming.len(), 0);
    }

    #[test]
    fn test_get_nodes_by_ids() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        for i in 0..5 {
            qb.insert_node(&Node {
                id: format!("id_{}", i),
                kind: NodeKind::Variable,
                name: format!("v{}", i),
                qualified_name: format!("v{}", i),
                file_path: "f.rs".to_string(),
                language: Language::Rust,
                updated_at: 1,
                ..Default::default()
            })
            .unwrap();
        }

        let ids = vec!["id_1".to_string(), "id_3".to_string(), "id_5".to_string()];
        let result = qb.get_nodes_by_ids(&ids).unwrap();
        assert_eq!(result.len(), 2); // id_5 不存在
        assert!(result.contains_key("id_1"));
        assert!(result.contains_key("id_3"));

        // 空列表
        let empty = qb.get_nodes_by_ids(&[]).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn test_get_node_by_qualified_name() {
        let (_tmp, db) = setup_db();
        let qb = QueryBuilder::new(db.connection());

        qb.insert_node(&Node {
            id: "qn_test".to_string(),
            kind: NodeKind::Struct,
            name: "MyStruct".to_string(),
            qualified_name: "src/lib.rs::MyStruct".to_string(),
            file_path: "src/lib.rs".to_string(),
            language: Language::Rust,
            updated_at: 1,
            ..Default::default()
        })
        .unwrap();

        let found = qb.get_node_by_qualified_name("src/lib.rs::MyStruct").unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().kind, NodeKind::Struct);

        let not_found = qb.get_node_by_qualified_name("nonexistent").unwrap();
        assert!(not_found.is_none());
    }
}
