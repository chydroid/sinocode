// =============================================================================
// SinoCode Tools - 变更 diff 段（工具结果 ↔ 界面展示的共享格式）
// =============================================================================
// 写文件类工具在结果文本里附一段 `--- 变更 diff ---`：紧凑行级 diff，每行
// `{:>6}` 右对齐行号 + `-`/`+` 符号 + 内容，只列真正变化的行（模型读它确认
// 改动，省 token）。界面侧（TUI 工具卡片、REPL 执行后输出）要把它着色画出来
// ——此前 TUI 自带一份解析、REPL 干脆没有，两边各猜一次格式。
//
// 这里把「生成」与「解析」的格式约定收成单一来源：
// - 生成：`executor::write_edit::generate_edit_diff_with_stats`（模型可见的同一段文本）
// - 解析：[`parse_change_diff_section`]（界面着色、行号、增删统计）
// - 统计：`变更统计: 新增 N 行, 删除 M 行` 一行，避免界面从被截断的 diff
//   反推行数（截断后行数不再等于真实改动量）。
//
// 格式是**文本约定**而非结构化字段：`ToolExecutionResult.metadata` 只在
// 工具执行器内部流转，CLI 的 `AppEvent::ToolCallResult` 没有 metadata 通道，
// 而结果文本本来就要进模型历史——同一份文本两用，不额外复制。

/// 变更 diff 段的分节标记（工具结果里的原文）
pub const CHANGE_DIFF_MARKER: &str = "--- 变更 diff ---";

/// 变更统计行的前缀
pub const CHANGE_STATS_PREFIX: &str = "变更统计: ";

/// diff 行类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// 分节/文件头（`@@ … @@`、`+++`/`---`）
    Header,
    /// 新增行（`+`）
    Added,
    /// 删除行（`-`）
    Removed,
    /// 上下文行（未变化）
    Context,
    /// 截断/无差异等提示行（`... 还有 N 行…`）
    Notice,
}

/// 解析后的 diff 行
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeLine {
    /// 行号：删除行是旧文件行号、新增行是新文件行号；`None` = 无行号（段头/提示）
    pub line_no: Option<usize>,
    /// 行类型
    pub kind: ChangeKind,
    /// 行内容（已去掉行号与符号前缀，**保留原有缩进**——代码 diff 的缩进是语义）
    pub content: String,
}

/// 格式化变更统计行（工具结果里 `--- 变更 diff ---` 之前的一行）
pub fn format_change_stats(added: usize, removed: usize) -> String {
    format!("{CHANGE_STATS_PREFIX}新增 {added} 行, 删除 {removed} 行")
}

/// 解析工具结果里的变更统计行；旧结果没有该行时返回 `None`
pub fn parse_change_stats(content: &str) -> Option<(usize, usize)> {
    let line = content
        .lines()
        .find(|l| l.trim_start().starts_with(CHANGE_STATS_PREFIX))?;
    let added = number_after(line, "新增 ")?;
    let removed = number_after(line, "删除 ")?;
    Some((added, removed))
}

/// 从结果文本里取目标文件路径（`文件: …` / `成功写入文件: …`）
///
/// 参数里的 `file_path` 被截断、或卡片是会话恢复出来的（只留结果文本）时，
/// 界面仍要能显示变更的目标文件。
pub fn parse_target_path(content: &str) -> Option<String> {
    for prefix in ["文件: ", "成功写入文件: "] {
        if let Some(rest) = content.lines().find_map(|l| l.trim().strip_prefix(prefix)) {
            let path = rest.trim();
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// 从结果文本里剥掉变更 diff 段（保留统计行与其它分节）
///
/// 卡片把 diff 单独着色渲染后，展开态正文若再原样带一段纯文本 diff，
/// 同一份改动会出现两遍。
pub fn strip_change_diff_section(content: &str) -> String {
    let Some(start) = content.find(CHANGE_DIFF_MARKER) else {
        return content.to_string();
    };
    let after = &content[start + CHANGE_DIFF_MARKER.len()..];
    // 段后若有下一个分节（`--- … ---`），从该处接上；否则段后内容全是 diff
    let tail = match after.find("\n--- ") {
        Some(idx) => &after[idx..],
        None => "",
    };
    let head = content[..start].trim_end();
    if tail.is_empty() {
        head.to_string()
    } else {
        format!("{head}\n{}", tail.trim_start_matches('\n').trim_end())
    }
}

/// 取 `key` 之后的连续数字（`新增 3 行` → 3）
fn number_after(line: &str, key: &str) -> Option<usize> {
    let start = line.find(key)? + key.len();
    let digits: String = line[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// 解析工具结果里的 `--- 变更 diff ---` 段
///
/// 段内行格式：`{:>6}` 行号 + `-`/`+`/空格 符号 + 空格 + 内容；也容忍没有
/// 行号前缀的 `- `/`+ ` 行（外部工具手工 diff）。段后的其它分节
/// （如 edit_file 的 `--- 编辑后上下文 (第 N 行) ---`）不属于 diff，遇到
/// 以 `---` 开头的行即结束。
///
/// 没有该段时返回空 vec——调用方据此判定「这次调用没产生变更」。
pub fn parse_change_diff_section(content: &str) -> Vec<ChangeLine> {
    let Some(start) = content.find(CHANGE_DIFF_MARKER) else {
        return Vec::new();
    };
    let body = &content[start + CHANGE_DIFF_MARKER.len()..];

    let mut out = Vec::new();
    for raw in body.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let t = line.trim_start();
        // 段结束：后续分节标题（编辑后上下文等）
        if t.starts_with("---") {
            break;
        }
        if t.starts_with("@@") {
            out.push(ChangeLine {
                line_no: None,
                kind: ChangeKind::Header,
                content: t.to_string(),
            });
            continue;
        }
        // 截断提示 `... 还有 N 行差异未显示（本行之后）`
        if t.starts_with("...") {
            out.push(ChangeLine {
                line_no: None,
                kind: ChangeKind::Notice,
                content: t.to_string(),
            });
            continue;
        }

        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        let (line_no, rest) = if digits > 0 {
            (
                t[..digits].parse::<usize>().ok(),
                // 行号与符号之间允许一个空格（`     1- ` / `     1 + `）
                t[digits..].strip_prefix(' ').unwrap_or(&t[digits..]),
            )
        } else {
            (None, t)
        };

        let (kind, content) = if let Some(r) = rest.strip_prefix("- ") {
            (ChangeKind::Removed, r)
        } else if let Some(r) = rest.strip_prefix("+ ") {
            (ChangeKind::Added, r)
        } else if let Some(r) = rest.strip_prefix('-') {
            (ChangeKind::Removed, r)
        } else if let Some(r) = rest.strip_prefix('+') {
            (ChangeKind::Added, r)
        } else if let Some(r) = rest.strip_prefix("  ") {
            // 上下文行：`{:>6}` + 符号列（空格）+ 分隔空格 + 内容
            (ChangeKind::Context, r)
        } else if let Some(r) = rest.strip_prefix(' ') {
            (ChangeKind::Context, r)
        } else {
            (ChangeKind::Context, rest)
        };
        out.push(ChangeLine {
            line_no,
            kind,
            content: content.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_roundtrip() {
        assert_eq!(format_change_stats(3, 1), "变更统计: 新增 3 行, 删除 1 行");
        let content = format!(
            "文件: /tmp/a.rs\n{}\n\n--- 变更 diff ---\n",
            format_change_stats(3, 1)
        );
        assert_eq!(parse_change_stats(&content), Some((3, 1)));
        assert_eq!(parse_change_stats("没有统计行的旧结果"), None);
    }

    #[test]
    fn parses_numbered_lines_and_keeps_indentation() {
        let content = "文件: /tmp/a.rs\n\n--- 变更 diff ---\n     1-     let x = 1;\n     1+     let y = 1;\n     2  let z = 2;";
        let lines = parse_change_diff_section(content);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].kind, ChangeKind::Removed);
        assert_eq!(lines[0].line_no, Some(1));
        assert_eq!(lines[0].content, "    let x = 1;", "缩进必须保留");
        assert_eq!(lines[1].kind, ChangeKind::Added);
        assert_eq!(lines[1].line_no, Some(1));
        assert_eq!(lines[2].kind, ChangeKind::Context);
        assert_eq!(lines[2].line_no, Some(2));
        assert_eq!(lines[2].content, "let z = 2;");
    }

    #[test]
    fn stops_at_the_next_section_and_marks_trailer() {
        let content = "--- 变更 diff ---\n     1- a\n     1+ b\n... 还有 5 行差异未显示（本行之后）\n--- 编辑后上下文 (第 1 行) ---\n     1\tcontext";
        let lines = parse_change_diff_section(content);
        assert_eq!(lines.len(), 3, "编辑后上下文不属于 diff: {lines:#?}");
        assert_eq!(lines[2].kind, ChangeKind::Notice);
        assert_eq!(lines[2].line_no, None);
    }

    #[test]
    fn no_section_yields_empty() {
        assert!(parse_change_diff_section("成功写入文件: /tmp/x").is_empty());
    }
}
