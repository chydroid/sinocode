//! 数据库行 → 类型映射
//!
//! 对应 codegraph 的 rowToNode / rowToEdge / rowToFileRecord

use rusqlite::Row;
use crate::types::*;

// R13-F20: 解析失败时记录 warn 日志的辅助函数
fn warn_parse_fail(field: &str, value: &str, context: &str) {
    tracing::warn!("{} 解析失败 ({}): {}", field, context, value);
}

pub fn row_to_node(row: &Row) -> rusqlite::Result<Node> {
    let kind_str = row.get::<_, String>("kind")?;
    let kind = kind_str.parse().unwrap_or_else(|_| {
        warn_parse_fail("node kind", &kind_str, "row_to_node");
        NodeKind::Variable
    });
    let lang_str = row.get::<_, String>("language")?;
    let language = lang_str.parse().unwrap_or_else(|_| {
        warn_parse_fail("node language", &lang_str, "row_to_node");
        Language::Unknown
    });
    Ok(Node {
        id: row.get("id")?,
        kind,
        name: row.get("name")?,
        qualified_name: row.get("qualified_name")?,
        file_path: row.get("file_path")?,
        language,
        start_line: row.get("start_line")?,
        end_line: row.get("end_line")?,
        start_column: row.get("start_column")?,
        end_column: row.get("end_column")?,
        docstring: row.get("docstring")?,
        signature: row.get("signature")?,
        visibility: row
            .get::<_, Option<String>>("visibility")?
            .as_deref()
            .and_then(|s| s.parse().ok()),
        is_exported: row.get::<_, i32>("is_exported")? != 0,
        is_async: row.get::<_, i32>("is_async")? != 0,
        is_static: row.get::<_, i32>("is_static")? != 0,
        is_abstract: row.get::<_, i32>("is_abstract")? != 0,
        decorators: parse_json_array(&row.get::<_, Option<String>>("decorators")?),
        type_parameters: parse_json_array(&row.get::<_, Option<String>>("type_parameters")?),
        return_type: row.get("return_type")?,
        updated_at: row.get("updated_at")?,
    })
}

pub fn row_to_edge(row: &Row) -> rusqlite::Result<Edge> {
    let metadata_str: Option<String> = row.get("metadata")?;
    let metadata = metadata_str.as_deref().and_then(|s| {
        serde_json::from_str(s).unwrap_or_else(|e| {
            warn_parse_fail("edge metadata", s, &format!("row_to_edge: {}", e));
            None
        })
    });

    let provenance_str: Option<String> = row.get("provenance")?;
    let provenance = provenance_str.as_deref().map(|s| match s {
        "tree-sitter" => EdgeProvenance::TreeSitter,
        "scip" => EdgeProvenance::Scip,
        _ => EdgeProvenance::Heuristic,
    });

    let line: Option<i64> = row.get("line")?;
    let col: Option<i64> = row.get("col")?;

    let kind_str = row.get::<_, String>("kind")?;
    let kind = kind_str.parse().unwrap_or_else(|_| {
        warn_parse_fail("edge kind", &kind_str, "row_to_edge");
        EdgeKind::References
    });

    Ok(Edge {
        source: row.get("source")?,
        target: row.get("target")?,
        kind,
        metadata,
        line: line.map(|l| l as u32),
        column: col.map(|c| c as u32),
        provenance,
    })
}

pub fn row_to_file_entry(row: &Row) -> rusqlite::Result<FileEntry> {
    let errors_str: Option<String> = row.get("errors")?;
    let errors = errors_str.as_deref().and_then(|s| {
        serde_json::from_str(s).unwrap_or_else(|e| {
            warn_parse_fail("file errors", s, &format!("row_to_file_entry: {}", e));
            None
        })
    }).unwrap_or_default();

    let lang_str = row.get::<_, String>("language")?;
    let language = lang_str.parse().unwrap_or_else(|_| {
        warn_parse_fail("file language", &lang_str, "row_to_file_entry");
        Language::Unknown
    });

    Ok(FileEntry {
        path: row.get("path")?,
        content_hash: row.get("content_hash")?,
        language,
        size: row.get("size")?,
        modified_at: row.get("modified_at")?,
        indexed_at: row.get("indexed_at")?,
        node_count: row.get("node_count")?,
        errors,
    })
}

pub fn row_to_unresolved_reference(row: &Row) -> rusqlite::Result<UnresolvedReference> {
    let candidates_str: Option<String> = row.get("candidates")?;
    let candidates = candidates_str.as_deref().and_then(|s| {
        serde_json::from_str(s).unwrap_or_else(|e| {
            warn_parse_fail("unresolved candidates", s, &format!("row_to_unresolved_reference: {}", e));
            None
        })
    }).unwrap_or_default();

    Ok(UnresolvedReference {
        from_node_id: row.get("from_node_id")?,
        reference_name: row.get("reference_name")?,
        reference_kind: row.get("reference_kind")?,
        line: row.get("line")?,
        column: row.get("col")?,
        candidates,
        file_path: row.get("file_path")?,
        language: row
            .get::<_, String>("language")?
            .parse()
            .unwrap_or(Language::Unknown),
    })
}

fn parse_json_array(s: &Option<String>) -> Vec<String> {
    s.as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}
