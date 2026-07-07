//! 数据库行 → 类型映射
//!
//! 对应 codegraph 的 rowToNode / rowToEdge / rowToFileRecord

use rusqlite::Row;
use crate::types::*;

pub fn row_to_node(row: &Row) -> rusqlite::Result<Node> {
    Ok(Node {
        id: row.get("id")?,
        kind: row
            .get::<_, String>("kind")?
            .parse()
            .unwrap_or(NodeKind::Variable),
        name: row.get("name")?,
        qualified_name: row.get("qualified_name")?,
        file_path: row.get("file_path")?,
        language: row
            .get::<_, String>("language")?
            .parse()
            .unwrap_or(Language::Unknown),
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
    let metadata = metadata_str
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());

    let provenance_str: Option<String> = row.get("provenance")?;
    let provenance = provenance_str.as_deref().map(|s| match s {
        "tree-sitter" => EdgeProvenance::TreeSitter,
        "scip" => EdgeProvenance::Scip,
        _ => EdgeProvenance::Heuristic,
    });

    let line: Option<i64> = row.get("line")?;
    let col: Option<i64> = row.get("col")?;

    Ok(Edge {
        source: row.get("source")?,
        target: row.get("target")?,
        kind: row
            .get::<_, String>("kind")?
            .parse()
            .unwrap_or(EdgeKind::References),
        metadata,
        line: line.map(|l| l as u32),
        column: col.map(|c| c as u32),
        provenance,
    })
}

pub fn row_to_file_entry(row: &Row) -> rusqlite::Result<FileEntry> {
    let errors_str: Option<String> = row.get("errors")?;
    let errors = errors_str
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    Ok(FileEntry {
        path: row.get("path")?,
        content_hash: row.get("content_hash")?,
        language: row
            .get::<_, String>("language")?
            .parse()
            .unwrap_or(Language::Unknown),
        size: row.get("size")?,
        modified_at: row.get("modified_at")?,
        indexed_at: row.get("indexed_at")?,
        node_count: row.get("node_count")?,
        errors,
    })
}

pub fn row_to_unresolved_reference(row: &Row) -> rusqlite::Result<UnresolvedReference> {
    let candidates_str: Option<String> = row.get("candidates")?;
    let candidates = candidates_str
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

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
