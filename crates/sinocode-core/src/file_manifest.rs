//! 压缩摘要文件清单（v1.0.414，对标 Pi compaction `file-operations`）。
//!
//! 程序化（不依赖 LLM）从待压缩消息的工具调用中提取「读过 / 改过」的文件，
//! 与旧摘要中内嵌的同名清单合并去重，再以 `<read-files>` / `<modified-files>`
//! 标签追加到压缩摘要末尾，实现**跨压缩累积**。
//!
//! 设计要点（与 Pi 对齐）：
//! - 只认真实文件工具的 `path` / `file_path` 参数：read_file 入读集，
//!   write_file / edit_file 系列（含已知别名）入修改集；`run_command`、
//!   grep/glob（pattern 非文件路径）、MCP/自定义工具一律不臆测；
//! - 修改优先：同一文件既读又改时只出现在 modified（`computeFileLists` 语义）；
//! - 清单段由宿主程序渲染，模型不参与生成：摘要落库前剥离模型模仿输出的
//!   同名段，再统一追加权威版本，保证多轮压缩后清单仍准确无幻觉。

use std::collections::BTreeSet;

use sinocode_models::types::ChatMessage;

/// 读类工具（canonical 名 + 解析层可能保留的别名）。
const READ_TOOLS: &[&str] = &["read_file"];

/// 修改类工具（canonical + 别名）。
///
/// 注：本项目 `delete_file` 别名映射到 run_command 执行，无法从工具名可靠
/// 识别删除操作，故不列入（宁漏不臆造）。
const MODIFIED_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "apply_patch",
    "create_file",
    "create",
    "new_file",
    "make_file",
    "modify",
    "modify_file",
    "update_file",
];

/// 每类清单保留的最大文件数（超出丢弃排序尾部并加省略提示，防止清单本身膨胀）。
const MAX_FILES_PER_LIST: usize = 200;

/// 单条路径的最大字符数（超长路径截断，防御极端参数污染摘要）。
const MAX_PATH_CHARS: usize = 500;

/// 一次压缩追踪到的文件操作集合。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileManifest {
    /// 仅读取、未修改的文件（排序去重）。
    pub read: BTreeSet<String>,
    /// 已写入 / 编辑的文件（排序去重）。
    pub modified: BTreeSet<String>,
}

impl FileManifest {
    fn add_path(set: &mut BTreeSet<String>, raw: &str) {
        let p = raw.trim();
        if p.is_empty() {
            return;
        }
        let p = if p.chars().count() > MAX_PATH_CHARS {
            let truncated: String = p.chars().take(MAX_PATH_CHARS).collect();
            truncated
        } else {
            p.to_string()
        };
        set.insert(p);
    }

    pub fn add_read(&mut self, path: &str) {
        Self::add_path(&mut self.read, path);
    }

    pub fn add_modified(&mut self, path: &str) {
        Self::add_path(&mut self.modified, path);
    }

    /// 合并另一清单（跨压缩累积）：修改集取并集，读集并入后剔除已修改文件。
    pub fn merge(&mut self, other: FileManifest) {
        self.modified.extend(other.modified);
        self.read.extend(other.read);
        self.read.retain(|p| !self.modified.contains(p));
    }

    /// 从历史摘要文本解析 `<read-files>` / `<modified-files>` 内嵌清单。
    ///
    /// 标签缺失、内容为空或格式松散（额外空白/换行）都安全返回空集。
    pub fn parse_embedded(text: &str) -> FileManifest {
        let mut manifest = FileManifest::default();
        if let Some(body) = extract_tag_body(text, "read-files") {
            for line in body.lines() {
                let line = line.trim();
                if !line.is_empty() && !line.starts_with("... [") {
                    manifest.add_read(line);
                }
            }
        }
        if let Some(body) = extract_tag_body(text, "modified-files") {
            for line in body.lines() {
                let line = line.trim();
                if !line.is_empty() && !line.starts_with("... [") {
                    manifest.add_modified(line);
                }
            }
        }
        // 兼容同一批旧数据里两标签都含某文件的情况
        manifest.read.retain(|p| !manifest.modified.contains(p));
        manifest
    }

    /// 剥离摘要文本中的清单标签段（连同紧邻空行），返回 trim_end 后的正文。
    ///
    /// 用于 finalize 前清除模型模仿输出的标签——权威清单由程序统一追加。
    pub fn strip_embedded(text: &str) -> String {
        let stripped = strip_tag(text, "read-files");
        let stripped = strip_tag(&stripped, "modified-files");
        stripped.trim_end().to_string()
    }

    /// 渲染 Pi 兼容的清单标签段；两类皆空时返回空串。
    pub fn render(&self) -> String {
        let mut sections: Vec<String> = Vec::with_capacity(2);
        if let Some(block) = render_list("read-files", &self.read) {
            sections.push(block);
        }
        if let Some(block) = render_list("modified-files", &self.modified) {
            sections.push(block);
        }
        if sections.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", sections.join("\n\n"))
        }
    }

    /// 是否没有任何文件记录。
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.modified.is_empty()
    }
}

/// 从（待压缩）消息列表中提取文件操作：仅看 assistant 的 tool_calls。
pub fn extract_from_messages(messages: &[&ChatMessage]) -> FileManifest {
    let mut manifest = FileManifest::default();
    for msg in messages {
        if msg.role != "assistant" {
            continue;
        }
        let Some(tool_calls) = msg.tool_calls.as_ref() else {
            continue;
        };
        for tc in tool_calls {
            let name = tc.function.name.as_str();
            let Some(path) = path_from_arguments(&tc.function.arguments) else {
                continue;
            };
            if MODIFIED_TOOLS.contains(&name) {
                manifest.add_modified(&path);
            } else if READ_TOOLS.contains(&name) {
                manifest.add_read(&path);
            }
            // run_command / grep / glob / MCP / 自定义工具：不臆测，跳过
        }
    }
    // 同批内既读又改 → 只留 modified
    manifest.read.retain(|p| !manifest.modified.contains(p));
    manifest
}

/// 从工具调用参数 JSON 提取文件路径（兼容 path / file_path 两种字段名）。
fn path_from_arguments(args_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(args_json).ok()?;
    for key in ["file_path", "path"] {
        if let Some(s) = value.get(key).and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// 取 `<tag>body</tag>` 的内部文本（大小写敏感，取第一对匹配）。
fn extract_tag_body(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close).map(|rel| start + rel)?;
    Some(text[start..end].to_string())
}

/// 移除文本中第一对 `<tag>…</tag>` 段（贪婪到首个闭合标签），含其前后紧邻空白行。
fn strip_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = text.find(&open) else {
        return text.to_string();
    };
    let Some(rel_end) = text[start..].find(&close) else {
        return text.to_string();
    };
    let end = start + rel_end + close.len();
    let mut out = format!("{}{}", &text[..start], &text[end..]);
    // 收敛移除后可能残留的连续 3+ 换行为 2 个
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out
}

/// 渲染单个清单块；集合为空返回 None，超限时截断排序尾部。
fn render_list(tag: &str, files: &BTreeSet<String>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let total = files.len();
    let mut lines: Vec<&str> = files
        .iter()
        .take(MAX_FILES_PER_LIST)
        .map(String::as_str)
        .collect();
    if total > MAX_FILES_PER_LIST {
        lines.push("... [more files omitted from this list]");
    }
    Some(format!("<{tag}>\n{}\n</{tag}>", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_call(name: &str, args: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: format!("id_{name}"),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    #[test]
    fn extracts_by_tool_whitelist_and_ignores_others() {
        let msgs = [
            ChatMessage::assistant_with_tools(
                "",
                vec![
                    tool_call("read_file", r#"{"path":"src/a.rs"}"#),
                    tool_call("read_file", r#"{"file_path":"src/b.rs"}"#),
                    tool_call("write_file", r#"{"file_path":"src/c.rs","content":"x"}"#),
                    tool_call("edit_file", r#"{"file_path":"src/d.rs","old_str":"1"}"#),
                    tool_call("apply_patch", r#"{"path":"src/e.patch"}"#),
                    // 非文件工具 / 无路径参数：忽略
                    tool_call("run_command", r#"{"command":"del foo.txt"}"#),
                    tool_call("grep", r#"{"pattern":"foo.txt"}"#),
                    tool_call("mcp__x__y", r#"{"path":"secret.txt"}"#),
                    // 坏 JSON：忽略
                    tool_call("read_file", "{not json"),
                ],
            ),
            // 非 assistant 消息不参与
            ChatMessage::tool_result("id_read_file", "ok"),
        ];
        let refs: Vec<&ChatMessage> = msgs.iter().collect();
        let m = extract_from_messages(&refs);

        assert_eq!(
            m.read.into_iter().collect::<Vec<_>>(),
            vec!["src/a.rs".to_string(), "src/b.rs".to_string()]
        );
        assert_eq!(
            m.modified.into_iter().collect::<Vec<_>>(),
            vec![
                "src/c.rs".to_string(),
                "src/d.rs".to_string(),
                "src/e.patch".to_string()
            ]
        );
    }

    #[test]
    fn file_both_read_and_modified_goes_only_to_modified() {
        let msgs = [
            ChatMessage::assistant_with_tools("", vec![tool_call("read_file", r#"{"path":"f"}"#)]),
            ChatMessage::assistant_with_tools("", vec![tool_call("edit_file", r#"{"path":"f"}"#)]),
        ];
        let refs: Vec<&ChatMessage> = msgs.iter().collect();
        let m = extract_from_messages(&refs);
        assert!(m.read.is_empty());
        assert_eq!(
            m.modified.into_iter().collect::<Vec<_>>(),
            vec!["f".to_string()]
        );
    }

    #[test]
    fn render_parse_roundtrip_and_empty() {
        let mut m = FileManifest::default();
        assert_eq!(m.render(), "");
        assert!(m.is_empty());

        m.add_read("b.txt");
        m.add_read("a.txt");
        m.add_modified("c.txt");

        let rendered = m.render();
        assert!(rendered.starts_with("\n\n<read-files>"));
        assert!(rendered.contains("<read-files>\na.txt\nb.txt\n</read-files>"));
        assert!(rendered.contains("<modified-files>\nc.txt\n</modified-files>"));

        let parsed = FileManifest::parse_embedded(&rendered);
        assert_eq!(parsed, m);
    }

    #[test]
    fn merge_accumulates_across_compactions() {
        // 旧摘要：读过 a/b，改过 c
        let previous = "\
# Summary
<read-files>
a
b
</read-files>
<modified-files>
c
</modified-files>";
        let mut merged = FileManifest::parse_embedded(previous);
        // 本轮：读了 c 和 d（c 已改过 → 仍只在 modified）
        let current = {
            let mut x = FileManifest::default();
            x.add_read("c");
            x.add_read("d");
            x
        };
        merged.merge(current);

        assert_eq!(
            merged.read.into_iter().collect::<Vec<_>>(),
            vec!["a".to_string(), "b".to_string(), "d".to_string()]
        );
        assert_eq!(
            merged.modified.into_iter().collect::<Vec<_>>(),
            vec!["c".to_string()]
        );
    }

    #[test]
    fn strip_removes_model_generated_sections() {
        let text = "\
## Goal
做事情

<read-files>
幻觉文件.txt
</read-files>

## Next Steps
继续";
        let stripped = FileManifest::strip_embedded(text);
        assert!(!stripped.contains("read-files"));
        assert!(!stripped.contains("幻觉文件"));
        assert!(stripped.contains("## Goal"));
        assert!(stripped.contains("## Next Steps"));

        // 无标签时原样（仅 trim_end）
        let plain = "no tags here\n  \n";
        assert_eq!(FileManifest::strip_embedded(plain), "no tags here");
    }

    #[test]
    fn long_list_is_capped() {
        let mut m = FileManifest::default();
        for i in 0..(MAX_FILES_PER_LIST + 50) {
            m.add_read(&format!("f{i:04}.rs"));
        }
        let rendered = m.render();
        assert!(rendered.contains("... [more files omitted from this list]"));
        // 标签体行数 = 上限 + 1 行省略提示
        let body = FileManifest::parse_embedded(&rendered);
        assert_eq!(body.read.len(), MAX_FILES_PER_LIST);
    }
}
