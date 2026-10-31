// =============================================================================
// SinoCode - Markdown 管道表格（TUI / REPL 共用）
// =============================================================================
// 模型输出里的表格此前按普通正文逐行画：分隔行 `|---|` 原样留在屏幕上，
// 列宽按「字符串长度」由模型自己拿空格凑（CJK 占两列，永远对不齐），一旦
// 超过可用宽度，折行会从中间切断某一行，后续物理行完全失去列结构。
//
// 本模块只产出**纯文本行**（含 box drawing 边框），两个渲染器共用：
// - TUI：`tui/table.rs` 按行套样式后转 `CachedRow`；
// - REPL / headless：`formatter.rs` 按行套 ANSI（plain 模式原样输出）。
//
// - 识别：表头行（含未转义 `|`）+ 分隔行（`---`/`:--:`/`--:`），列数一致；
// - 对齐：按分隔行的冒号取左/中/右，宽度用 unicode-width（CJK 占 2 列）；
// - 超宽：按「最宽列优先」收缩列宽，单元格在自己的列内折行（词间断行 +
//   CJK 硬折，宽字符不跨断点），整表宽度始终 ≤ 可用宽度；
// - 放不下（宽度连每列 1 格都保证不了）：返回 None，调用方回退为原文。

use unicode_width::UnicodeWidthChar;

/// 单元格水平对齐（来自分隔行）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

/// 纯文本表格行的角色：调用方据此决定样式（边框/表头/正文）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    Border,
    Header,
    Body,
}

/// 渲染产物：一行纯文本 + 角色
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TableLine {
    pub kind: RowKind,
    pub text: String,
}

/// 拆一行的单元格：`\|` 是字面竖线；首尾竖线造成的空单元丢弃。
pub(crate) fn split_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('|') {
        return None;
    }
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                cur.push('|');
            }
            '|' => cells.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    cells.push(cur);
    if cells.first().is_some_and(|c| c.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    if cells.is_empty() || cells.iter().all(|c| c.trim().is_empty()) {
        return None;
    }
    Some(cells.into_iter().map(|c| c.trim().to_string()).collect())
}

/// 分隔行 → 每列对齐；不是合法分隔行返回 None（列数匹配由调用方校验）
pub(crate) fn parse_delimiter(line: &str) -> Option<Vec<Align>> {
    let cells = split_row(line)?;
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let c = cell.trim();
        let left = c.starts_with(':');
        let right = c.len() >= 2 && c.ends_with(':');
        let dashes = c.trim_start_matches(':').trim_end_matches(':');
        if dashes.is_empty() || !dashes.chars().all(|ch| ch == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        });
    }
    Some(aligns)
}

/// 表体行按表头列数截断/补空（GFM：多余列丢弃、缺失列补空）
pub(crate) fn normalize_cells(cells: &mut Vec<String>, ncols: usize) {
    cells.truncate(ncols);
    cells.resize(ncols, String::new());
}

/// 把已识别的表格渲染成纯文本行；超宽时收缩列宽并折行，放不下返回 None
pub(crate) fn render_table(
    header: &[String],
    aligns: &[Align],
    body: &[Vec<String>],
    width: usize,
) -> Option<Vec<TableLine>> {
    if header.is_empty() || aligns.len() != header.len() {
        return None;
    }
    let col_widths = layout_widths(header, body, width)?;
    let mut out = Vec::with_capacity(body.len() * 2 + 3);
    out.push(border_row('┌', '┬', '┐', &col_widths));
    out.extend(layout_row(header, &col_widths, aligns, RowKind::Header));
    if body.is_empty() {
        out.push(border_row('└', '┴', '┘', &col_widths));
        return Some(out);
    }
    out.push(border_row('├', '┼', '┤', &col_widths));
    for (i, row) in body.iter().enumerate() {
        out.extend(layout_row(row, &col_widths, aligns, RowKind::Body));
        if i + 1 < body.len() {
            out.push(border_row('├', '┼', '┤', &col_widths));
        }
    }
    out.push(border_row('└', '┴', '┘', &col_widths));
    Some(out)
}

/// 计算列宽：自然宽度优先，超宽时从最宽列开始收缩，保证整表 ≤ `width`
fn layout_widths(header: &[String], body: &[Vec<String>], width: usize) -> Option<Vec<usize>> {
    let ncols = header.len();
    // 每行 = `│` + n 个「空格 + 内容 + 空格 + │」
    let overhead = 3usize.checked_mul(ncols)?.checked_add(1)?;
    if width < overhead.checked_add(ncols)? {
        return None;
    }
    let avail = width - overhead;
    let mut widths: Vec<usize> = header.iter().map(|c| display_width(c).max(1)).collect();
    for row in body {
        for (i, cell) in row.iter().enumerate().take(ncols) {
            widths[i] = widths[i].max(display_width(cell));
        }
    }
    let mut total: usize = widths.iter().sum();
    while total > avail {
        let Some((idx, w)) = widths.iter().enumerate().max_by_key(|(_, w)| **w) else {
            break;
        };
        if *w <= 1 {
            break;
        }
        widths[idx] -= 1;
        total -= 1;
    }
    (total <= avail).then_some(widths)
}

/// 画一条横线：`┌──┬──┐` / `├──┼──┤` / `└──┴──┘`
fn border_row(left: char, mid: char, right: char, widths: &[usize]) -> TableLine {
    let mut s = String::with_capacity(widths.iter().sum::<usize>() + widths.len() * 3 + 1);
    s.push(left);
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            s.push(mid);
        }
        push_spaces(&mut s, w + 2, '─');
    }
    s.push(right);
    TableLine {
        kind: RowKind::Border,
        text: s,
    }
}

/// 一行单元格 → 若干物理行（单元格在列宽内折行，按对齐补空格）
fn layout_row(
    cells: &[String],
    widths: &[usize],
    aligns: &[Align],
    kind: RowKind,
) -> Vec<TableLine> {
    let wrapped: Vec<Vec<String>> = widths
        .iter()
        .enumerate()
        .map(|(i, w)| wrap_cell(cells.get(i).map(String::as_str).unwrap_or(""), *w))
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
    (0..height)
        .map(|line| {
            let mut s = String::with_capacity(widths.iter().sum::<usize>() + widths.len() * 3 + 1);
            s.push('│');
            for (i, w) in widths.iter().enumerate() {
                let text = wrapped[i].get(line).map(String::as_str).unwrap_or("");
                let pad = w.saturating_sub(display_width(text));
                s.push(' ');
                match aligns[i] {
                    Align::Left => {
                        s.push_str(text);
                        push_spaces(&mut s, pad, ' ');
                    }
                    Align::Right => {
                        push_spaces(&mut s, pad, ' ');
                        s.push_str(text);
                    }
                    Align::Center => {
                        let left = pad / 2;
                        push_spaces(&mut s, left, ' ');
                        s.push_str(text);
                        push_spaces(&mut s, pad - left, ' ');
                    }
                }
                s.push(' ');
                s.push('│');
            }
            TableLine { kind, text: s }
        })
        .collect()
}

/// 单元格折行：词间断行（断点空白被吃掉）+ CJK 硬折，宽字符不跨断点
fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    if display_width(text) <= width {
        return vec![text.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    let mut cur_w = 0usize;
    // cur 里最近一个空白的位置（断在此处：前段不含它，后段跳过它）
    let mut break_at: Option<usize> = None;
    for c in text.chars() {
        let cw = c.width().unwrap_or(0);
        if cur_w + cw > width && !cur.is_empty() {
            match break_at {
                Some(at) => {
                    let mut rest = cur.split_off(at);
                    out.push(cur.iter().collect());
                    while rest.first().is_some_and(|ch| ch.is_whitespace()) {
                        rest.remove(0);
                    }
                    cur = rest;
                    cur_w = cur.iter().map(|ch| ch.width().unwrap_or(0)).sum();
                }
                None => {
                    out.push(cur.iter().collect());
                    cur.clear();
                    cur_w = 0;
                }
            }
            break_at = None;
        }
        cur.push(c);
        cur_w += cw;
        if c.is_whitespace() {
            break_at = Some(cur.len() - 1);
        }
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur.iter().collect());
    }
    out
}

fn push_spaces(s: &mut String, n: usize, ch: char) {
    s.extend(std::iter::repeat_n(ch, n));
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(rows: &[TableLine]) -> Vec<String> {
        rows.iter().map(|r| r.text.clone()).collect()
    }

    fn widths_of(rows: &[TableLine]) -> Vec<usize> {
        rows.iter().map(|r| display_width(&r.text)).collect()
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
        assert_eq!(
            parse_delimiter("| --- |").unwrap(),
            vec![Align::Left],
            "单列分隔行合法，列数与表头的匹配由调用方校验"
        );
    }

    #[test]
    fn cjk_columns_are_padded_by_display_width() {
        let header = vec!["名称".to_string(), "状态".to_string()];
        let aligns = vec![Align::Left, Align::Left];
        let body = vec![
            vec!["alpha".to_string(), "OK".to_string()],
            vec!["中文名字".to_string(), "失败".to_string()],
        ];
        let rows = render_table(&header, &aligns, &body, 40).unwrap();
        let widths = widths_of(&rows);
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "表格每行显示宽度必须一致: {widths:?}"
        );
        // 两列宽度按最宽内容（中文名字=8 / 状态=4）算：8 + 4 + 结构 7 = 19
        assert!(
            widths.iter().all(|w| *w == 19),
            "列宽必须按显示宽度对齐: {:?}",
            text_of(&rows)
        );
        assert!(text_of(&rows)
            .iter()
            .any(|l| l.contains("│ 中文名字 │ 失败 │")));
    }

    #[test]
    fn alignment_from_delimiter_is_honoured() {
        let header = vec!["left".to_string(), "mid".to_string(), "right".to_string()];
        let aligns = vec![Align::Left, Align::Center, Align::Right];
        let body = vec![vec!["a".to_string(), "b".to_string(), "c".to_string()]];
        let rows = render_table(&header, &aligns, &body, 40).unwrap();
        assert!(
            text_of(&rows).iter().any(|l| l == "│ a    │  b  │     c │"),
            "左/中/右对齐各就各位: {:?}",
            text_of(&rows)
        );
    }

    #[test]
    fn wide_table_shrinks_and_wraps_without_losing_content() {
        let header = vec!["名称".to_string(), "说明".to_string()];
        let aligns = vec![Align::Left, Align::Left];
        let body = vec![vec![
            "中文名字".to_string(),
            "很长的说明文字，用来检查折行后的对齐情况".to_string(),
        ]];
        let rows = render_table(&header, &aligns, &body, 28).unwrap();
        assert!(
            widths_of(&rows).iter().all(|w| *w <= 28),
            "整表不得超过可用宽度: {:?}",
            widths_of(&rows)
        );
        let squeezed: String = text_of(&rows)
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace() && !"┌┬┐├┼┤└┴┘│─".contains(*c))
            .collect();
        assert!(
            squeezed.contains("很长的说明文字，用来检查折行后的对齐情况"),
            "折行不得丢字: {squeezed:?}"
        );
        assert!(
            rows.len() > 5,
            "超宽单元格应折成多行（而非截断）: {:?}",
            text_of(&rows)
        );
    }

    #[test]
    fn too_narrow_falls_back_to_none() {
        let header = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let aligns = vec![Align::Left; 3];
        let body = vec![vec!["1".to_string(), "2".to_string(), "3".to_string()]];
        assert!(render_table(&header, &aligns, &body, 8).is_none());
    }

    #[test]
    fn word_wrap_breaks_at_whitespace_and_eats_one() {
        assert_eq!(
            wrap_cell("alpha beta gamma", 11),
            vec!["alpha beta", "gamma"]
        );
    }

    #[test]
    fn cjk_hard_wraps_without_crossing_wide_chars() {
        let rows = wrap_cell(&"汉".repeat(10), 10);
        assert_eq!(rows, vec!["汉".repeat(5), "汉".repeat(5)]);
    }
}
