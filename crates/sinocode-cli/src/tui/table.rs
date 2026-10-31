// =============================================================================
// SinoCode TUI - Markdown 管道表格（检测 + 上色适配）
// =============================================================================
// 表格的识别与排版在 `crate::markdown_table`（REPL 共用），这里只做两件事：
// 从对话行序列里认出「表头 + 分隔行 + 表体」的范围，并把纯文本行按角色
// （边框/表头/正文）套上主题色转成 `CachedRow`。

use ratatui::style::Style;

use super::rows::CachedRow;
use crate::markdown_table::{self, RowKind};

/// 识别并从 `lines[start]` 渲染一张表；不是表则返回 `None`。
///
/// 返回 `(物理行, 表格结束后的下一行下标)`：调用方从下一行继续扫描，
/// 表格行不会再落进普通折行（每行已保证 ≤ `width`）。
pub(super) fn render_markdown_table(
    lines: &[&str],
    start: usize,
    width: usize,
    border: Style,
    header: Style,
    body: Style,
) -> Option<(Vec<CachedRow>, usize)> {
    let header_cells = markdown_table::split_row(lines.get(start)?)?;
    let aligns = markdown_table::parse_delimiter(lines.get(start + 1)?)?;
    if aligns.len() != header_cells.len() {
        return None;
    }

    // 表体：后续仍含竖线的非空行（空行/普通段落即结束）
    let mut end = start + 2;
    let mut body_rows: Vec<Vec<String>> = Vec::new();
    while end < lines.len() {
        let line = lines[end];
        if line.trim().is_empty() || !line.contains('|') {
            break;
        }
        let Some(mut cells) = markdown_table::split_row(line) else {
            break;
        };
        markdown_table::normalize_cells(&mut cells, aligns.len());
        body_rows.push(cells);
        end += 1;
    }

    let rendered = markdown_table::render_table(&header_cells, &aligns, &body_rows, width)?;
    let rows = rendered
        .into_iter()
        .map(|line| {
            let style = match line.kind {
                RowKind::Border => border,
                RowKind::Header => header,
                RowKind::Body => body,
            };
            CachedRow::styled(style, line.text)
        })
        .collect();
    Some((rows, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown_table::{parse_delimiter, split_row, Align};
    use ratatui::style::Color;
    use unicode_width::UnicodeWidthChar;

    fn paint() -> (Style, Style, Style) {
        (
            Style::default().fg(Color::DarkGray),
            Style::default().fg(Color::White),
            Style::default().fg(Color::White),
        )
    }

    fn rows_to_strings(rows: &[CachedRow]) -> Vec<String> {
        rows.iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            .collect()
    }

    fn table_widths(rows: &[CachedRow]) -> Vec<usize> {
        rows.iter()
            .map(|r| {
                r.spans
                    .iter()
                    .flat_map(|s| s.text.chars())
                    .map(|c| c.width().unwrap_or(0))
                    .sum()
            })
            .collect()
    }

    #[test]
    fn split_row_handles_outer_pipes_and_escapes() {
        assert_eq!(split_row("| a | b |").unwrap(), vec!["a", "b"]);
        assert_eq!(split_row("a | b").unwrap(), vec!["a", "b"]);
        assert_eq!(split_row(r"| a \| b | c |").unwrap(), vec!["a | b", "c"]);
        assert!(split_row("no pipes here").is_none());
        assert!(split_row("|  |").is_none());
    }

    #[test]
    fn delimiter_parses_alignment() {
        assert_eq!(
            parse_delimiter("|:---|---:|:--:|").unwrap(),
            vec![Align::Left, Align::Right, Align::Center]
        );
        assert!(parse_delimiter("| a | b |").is_none());
        assert_eq!(parse_delimiter("| --- |").unwrap(), vec![Align::Left]);
    }

    #[test]
    fn table_requires_header_plus_delimiter() {
        let (b, h, t) = paint();
        let lines = ["| a | b |", "|---|---|", "| 1 | 2 |"];
        assert!(render_markdown_table(&lines, 0, 40, b, h, t).is_some());
        let not_table = ["a | b", "普通分隔线"];
        assert!(render_markdown_table(&not_table, 0, 40, b, h, t).is_none());
        let prose = ["用 a | b 表示或", "---|---"];
        // 表头有管道、分隔行合法 → 按表格处理（GFM 同语义）
        assert!(render_markdown_table(&prose, 0, 40, b, h, t).is_some());
    }

    #[test]
    fn cjk_columns_are_padded_by_display_width() {
        let (b, h, t) = paint();
        let lines = [
            "| 名称 | 状态 |",
            "|---|---|",
            "| alpha | OK |",
            "| 中文名字 | 失败 |",
        ];
        let (rows, next) = render_markdown_table(&lines, 0, 40, b, h, t).unwrap();
        assert_eq!(next, 4);
        let widths = table_widths(&rows);
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "表格每行显示宽度必须一致: {widths:?}"
        );
        let text = rows_to_strings(&rows);
        assert!(
            text.iter().any(|l| l.contains("│ 中文名字 │ 失败 │")),
            "CJK 按显示宽度补齐: {text:?}"
        );
    }

    #[test]
    fn roles_map_to_their_styles() {
        let border = Style::default().fg(Color::DarkGray);
        let header = Style::default().fg(Color::Cyan);
        let body = Style::default().fg(Color::White);
        let lines = ["| a | b |", "|---|---|", "| 1 | 2 |"];
        let (rows, _) = render_markdown_table(&lines, 0, 40, border, header, body).unwrap();
        assert_eq!(rows[0].spans[0].style.fg, Some(Color::DarkGray));
        assert_eq!(rows[1].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(rows[3].spans[0].style.fg, Some(Color::White));
    }
}
