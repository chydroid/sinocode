//! tree-sitter 节点辅助函数
//!
//! 对应 codegraph 的 src/extraction/tree-sitter-helpers.ts

use tree_sitter::Node as SyntaxNode;

/// 从语法节点提取文本
pub fn get_node_text<'a>(node: SyntaxNode<'a>, source: &'a str) -> &'a str {
    &source[node.start_byte()..node.end_byte()]
}

/// 收集节点的所有命名子节点
///
/// tree-sitter 0.22 的 `named_children()` 需要 `TreeCursor` 参数，
/// 此辅助函数用 `named_child_count()` + `named_child(i)` 收集到 Vec。
pub fn named_children_vec<'a>(node: SyntaxNode<'a>) -> Vec<SyntaxNode<'a>> {
    let count = node.named_child_count();
    (0..count).filter_map(|i| node.named_child(i)).collect()
}

/// 按字段名查找子节点
pub fn get_child_by_field<'a>(
    node: SyntaxNode<'a>,
    field_name: &str,
) -> Option<SyntaxNode<'a>> {
    node.child_by_field_name(field_name)
}

/// 获取节点前导文档注释
///
/// 向左查找连续的注释节点，剥离注释标记后返回。
/// 会穿过包装节点（export_statement、decorated_definition 等）。
pub fn get_preceding_docstring<'a>(
    node: SyntaxNode<'a>,
    source: &'a str,
) -> Option<String> {
    // 穿过包装节点
    let mut anchor = node;
    while let Some(parent) = anchor.parent() {
        if is_wrapper_type(parent.kind()) {
            anchor = parent;
        } else {
            break;
        }
    }

    let mut sibling = anchor.prev_named_sibling();
    let mut comments: Vec<String> = Vec::new();

    while let Some(sib) = sibling {
        if is_comment_type(sib.kind()) {
            comments.insert(0, get_node_text(sib, source).to_string());
            sibling = sib.prev_named_sibling();
        } else {
            break;
        }
    }

    if comments.is_empty() {
        return None;
    }

    // 剥离注释标记
    let cleaned: Vec<String> = comments.iter().map(|c| clean_comment_markers(c)).collect();
    let result = cleaned.join("\n").trim().to_string();
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// 判断节点类型是否为声明包装节点
fn is_wrapper_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "export_statement"
            | "decorated_definition"
            | "lexical_declaration"
            | "variable_declaration"
            | "variable_declarator"
            | "ambient_declaration"
    )
}

/// 判断节点类型是否为注释
fn is_comment_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "comment" | "line_comment" | "block_comment" | "documentation_comment"
    )
}

/// 剥离注释语法标记
fn clean_comment_markers(comment: &str) -> String {
    let c = comment.trim();

    // 块注释: /* ... */ 或 /** ... */ 或 /*! ... */
    if c.starts_with("/*") {
        let inner = c
            .trim_start_matches("/*")
            .trim_end_matches("*/")
            .trim_start_matches('!')
            .trim();
        // 逐行处理块注释续行（* foo）
        return inner
            .lines()
            .map(|line| {
                let trimmed = line.trim_start();
                if trimmed.starts_with('*') && !trimmed.starts_with("*/") {
                    trimmed[1..].trim_start().to_string()
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
    }

    // 逐行处理行注释标记
    c.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            // Rust/Swift doc: /// or //!（必须在 // 之前检查）
            if let Some(rest) = trimmed.strip_prefix("///").or_else(|| trimmed.strip_prefix("//!")) {
                rest.trim_start().to_string()
            }
            // C/C++/JS/TS: //  |  Lua: --（同为 2 字符前缀，逻辑一致）
            else if let Some(rest) = trimmed.strip_prefix("//").or_else(|| trimmed.strip_prefix("--")) {
                rest.trim_start().to_string()
            }
            // Python/Ruby/shell: #  |  Block continuation: * foo（同为 1 字符前缀，逻辑一致）
            else if let Some(rest) = trimmed.strip_prefix('#').or_else(|| trimmed.strip_prefix('*')) {
                rest.trim_start().to_string()
            }
            // Erlang: %
            else if let Some(rest) = trimmed.strip_prefix('%') {
                rest.trim_start_matches('%').trim_start().to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 检查节点是否在特定父节点类型内
pub fn is_inside_parent_type<'a>(
    node: SyntaxNode<'a>,
    parent_type: &str,
) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == parent_type {
            return true;
        }
        current = parent.parent();
    }
    false
}

/// 向上查找指定类型的父节点
pub fn find_parent_type<'a>(
    node: SyntaxNode<'a>,
    parent_type: &str,
) -> Option<SyntaxNode<'a>> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == parent_type {
            return Some(parent);
        }
        current = parent.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_comment_markers_c_style() {
        assert_eq!(clean_comment_markers("/* hello */"), "hello");
        assert_eq!(clean_comment_markers("/** doc */"), "doc");
    }

    #[test]
    fn test_clean_comment_markers_line() {
        assert_eq!(clean_comment_markers("// hello"), "hello");
        assert_eq!(clean_comment_markers("/// rust doc"), "rust doc");
        assert_eq!(clean_comment_markers("//! module doc"), "module doc");
        assert_eq!(clean_comment_markers("# python comment"), "python comment");
    }

    #[test]
    fn test_clean_comment_markers_block_continuation() {
        let input = "/* line 1\n * line 2\n * line 3 */";
        let result = clean_comment_markers(input);
        assert!(result.contains("line 1"));
        assert!(result.contains("line 2"));
        assert!(result.contains("line 3"));
    }
}
